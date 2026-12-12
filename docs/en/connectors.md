[Docs](README.md) · [Русский](../ru/connectors.md)

# Write a connector

A connector is trusted Python code installed in the worker, not a sandbox. A
`Provider` declares a source kind and its configuration schema; a graph action
is a separate handler with its own inputs and outputs. A source is bound to an
action through its `source` input. Resource facets implement
the typed resource contract; they are not ordinary graph actions. `ctx.run_tool`
is for running an external executable with the worker's tool logging and
redaction facilities, not for registering a provider. See [resources](resources.md)
and [providers](providers.md).

## A separate package

Create `pyproject.toml`:

```toml
[project]
name = "urm-status-example"
version = "0.1.0"
requires-python = ">=3.13,<3.14"
dependencies = ["httpx>=0.28", "pydantic>=2"]

[project.entry-points."urm.plugins"]
status_example = "status_example.plugin"

[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"

[tool.hatch.build.targets.wheel]
packages = ["src/status_example"]
```

Create an empty `src/status_example/__init__.py` and
`src/status_example/plugin.py`:

```python
import httpx
from typing import Self
from pydantic import BaseModel, ConfigDict, Field, HttpUrl, model_validator
from urm_worker.plugins import ActionContext, Capabilities, Provider, SecretRef, action


class StatusConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")
    endpoint: HttpUrl
    token_ref: SecretRef

    @model_validator(mode="after")
    def secure_endpoint(self) -> Self:
        url = self.endpoint
        if url.scheme != "https" or url.username or url.password or url.query or url.fragment:
            raise ValueError("endpoint must be HTTPS without credentials, query or fragment")
        return self


class StatusProvider(Provider):
    kind = "example.status"
    config_schema = StatusConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("example.status_read",))


class StatusInput(BaseModel):
    model_config = ConfigDict(extra="forbid")
    source: StatusConfig


class StatusOutput(BaseModel):
    status_code: int = Field(ge=100, le=599)


@action("example.status_read", inputs=StatusInput, outputs=StatusOutput,
        example_output={"status_code": 200})
async def status_read(ctx: ActionContext, inp: StatusInput) -> StatusOutput:
    token = await ctx.secret(inp.source.token_ref)
    async with httpx.AsyncClient(timeout=5.0, follow_redirects=False) as client:
        async with client.stream(
            "GET", str(inp.source.endpoint),
            headers={"Authorization": f"Bearer {token.get_secret_value()}"},
        ) as response:
            return StatusOutput(status_code=response.status_code)
```

This reads the status code without downloading the response body. Restrict who
can configure sources and edit and publish processes, and enforce
appropriate network egress policy. Use an endpoint you control; do not put
credentials in URLs or log the token. Adapt the response and error handling to
your service. `example_output` is only a dry-run result, not a connectivity test.

## Install and use

1. Build a wheel with `uv build` in the package directory. Install it and its
   dependencies into the **existing worker Python environment**, for example
   `uv pip install --python /path/to/worker-venv/bin/python dist/urm_status_example-0.1.0-py3-none-any.whl`.
   For a container deployment, build a derived worker image that installs the
   wheel in the worker's environment; redeploy that image. Repeat on every
   worker that executes the process.
2. Restart the worker. Its loader discovers `urm.plugins`, computes the package
   content digest and registers the manifest with the API. Confirm the provider
   and `example.status_read` appear in the source and action catalogs. A package
   mounted as source is also supported, but the packaged entry point is the
   installation route used here.
3. Create the token in the URM secret store. In the source dialog choose
   `example.status` and enter, for example,
   `{"endpoint":"https://service.example.org/status","token_ref":"status-token"}`.
   Source configuration uses the secret **name**, not its value. On save, the
   API validates the configuration against the provider schema; this does not
   prove the remote service is reachable.
4. Add a launch-form string field named `status_source` with
   `"x-urm-source-kind": "example.status"`. In the process editor add
   `example.status_read` and bind its `source` input to
   `{{ form.status_source }}`. The selector displays source names but passes
   the selected source UUID, not its name. Before invoking the action the worker
   resolves that UUID to the source configuration; the handler resolves its
   secret reference via `ctx.secret`. Do not construct the configuration in
   the graph. Publish the process and run it with an authorized account.

Publication pins action schemas, package and digest. A code change requires a
worker restart and a new publication to pin the new digest; existing runs retain
their original pins. An unchanged published graph needs an explicit pin refresh
through publication preview; see [publication rules](workflows.md).
If installed files change without a restart, the loader
refuses the stale action instead of running it under a new identity.
