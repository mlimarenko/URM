# URM documentation

[![Latest release](https://img.shields.io/github/v/release/mlimarenko/URM?style=flat-square&logo=github&color=16855b)](https://github.com/mlimarenko/URM/releases)
[![Install with Docker Compose v2 (minimum)](https://img.shields.io/badge/Docker-Compose_v2-1769aa?style=flat-square&logo=docker&logoColor=white)](installation.md)

[Repository](../../README.md) · [Русский](../ru/README.md)

| Task | Guide |
| --- | --- |
| Explore screens, graph editor and run view | [UI Tour](UI-TOUR.md) |
| Install, connect an IdP and upgrade | [Installation](installation.md) |
| Understand components, inventory and execution | [Architecture](architecture.md) |
| Write and install your own connector | [Connector SDK](connectors.md) |
| Describe resources and managed operations | [Resource contract](resources.md) |
| Check a built-in provider's supported operations | [Providers](providers.md) |
| Create and publish a workflow | [Workflows](workflows.md) |
| Configure forms, object selectors and secret fields | [Forms](forms.md) |
| Grant, adopt, renew or revoke access | [Access](access.md) |
| Monitor execution, diagnose errors and manage retention | [Operations](operations.md) |
| Configure authority and protect secrets | [Security](security.md) |
| Change code and run checks | [Development](development.md) |
| Understand versions and publication | [Releases](releases.md) |
| Inspect the ADWS/Kerberos and codec contract | [ADWS](adws.md) |

These documents describe this code version. An integration does not imply
identical operations on different servers. For LDAP/AD, first read the
[provider limitations](providers.md); dry runs do not verify external effects.
The documentation contains no installation keys or organization-specific data
or configuration.
