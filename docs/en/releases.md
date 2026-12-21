[Documentation](README.md) · [Русский](../ru/releases.md)

# Versions and releases

URM code is distributed under [MIT](../../LICENSE). Third-party terms remain in
the [third-party notices](../third-party-notices/README.md).
Public source and stable releases:
[github.com/mlimarenko/URM](https://github.com/mlimarenko/URM).

## For users

Read [`CHANGELOG.md`](../../CHANGELOG.md) and install a matching API/worker
pair. `GET /version` returns the Cargo package version in `version` and the
source commit and build time in `revision` and `built_at` when supplied at
build time. Verify these against the release bundle and image
digests. A tag name or package version alone does not identify the running build.

These version domains are independent:

| Domain | Meaning |
| --- | --- |
| Package version | The API, portal and worker declare `0.0.1`. Connector packages have independent versions. |
| Release version | CI selects an RC from the latest public stable release; the public publisher selects the next stable version |
| Database baseline | One initial SQLx migration at version `1`, for an empty application database |
| Executable format | Graph `schema_version: 1` and fingerprint `sandboxed-jinja2-typed-filters-v1` |
| Process revision | Each newly published catalog process starts at revision `1`; later publication changes increment its own revision |

Compose runs `postgres:19-trixie`. An existing PostgreSQL 18 volume needs an
explicit migration that preserves the URM database and both Temporal databases
(`temporal` and `temporal_visibility`) before changing the major image; never
delete the volume or accept an empty database as an upgrade. See
[PostgreSQL 19](installation.md#postgresql-19).

### Fresh database baseline

The initial migration replaces the former migration chain. Its version-1
checksum differs from the old baseline; an existing migration ledger cannot
be upgraded in place. Do not delete ledger entries, replace checksums or waive
SQLx validation.

Moving an existing installation to this baseline requires an explicitly
authorized reset of its URM application data and workflow state. Archive the
old data and installation keys, and verify restoration before the reset.
Keep both API and worker stopped through the deployment owner's desired state:
the new API must not contact the old ledger, and the old API must not initialize
the empty database. Start only the verified matching API/worker pair after the
URM database and workflow state have been reinitialized.

Scope the reset to URM-owned data. Preserve external directory accounts, other
applications and shared PostgreSQL or Temporal services. A schema rebase does
not authorize resetting them. Returning to an old release requires its matching
database and workflow state, not merely an older image.

### Initial catalog publication

The API image owns the catalog copied from `templates/`. After the worker
registers its current plugin manifest, native catalog sync publishes the 27
root JSON documents. In an empty database, each starts at revision `1` with
current executable pins. This initialization does not execute the processes
or import requests, run history, grants or custom templates.

Catalog sync ignores subdirectories. Import [offboarding](../../templates/examples/offboarding/README.md)
manually and choose the directory and organizational units for your installation.
The catalog contains no production AD credentials or default directory settings.

A fresh baseline is not a reset-on-start policy. Once requests are accepted,
their executable snapshots retain their pins. For subsequent compatible
updates and recovery, follow [installation](installation.md).

## For maintainers

Add release notes to `Unreleased` in `CHANGELOG.md`. The publisher inserts
the stable version at release time. Internal release candidates do not
publish to GitHub. A database or workflow reset never resets release numbers.

Before pushing an incompatible baseline to a deployment branch, verify that
automation cannot restart either service during maintenance. Keep both
services stopped until the reset and build identity checks are complete.
If automatic sync is off, sync only the approved workloads, excluding the
Temporal schema Job. Updating image references alone does not verify a
running installation.

The public `main` branch is an append-only sequence of `Release <version>`
snapshot commits, not private development history. Each snapshot contains
the shared catalog, opt-in examples and local checks, without organization
templates or deployment automation. `.public-release.json` binds the version
to its source commit and pipeline. It is not application configuration.

Publication must not replace an existing tag with different content,
overwrite foreign history or expose private configuration, backups,
passwords or organizational data. Preserve required licenses, notices,
lockfiles and documentation needed to use the published code. Check the
exported tree and built images, not a mutable working directory.
