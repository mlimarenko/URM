# API parser dependency notices

These notices accompany the parser dependencies listed below. The API runtime
image includes this directory at `/usr/share/doc/urm/third-party-notices/`.
Upstream license texts are retained verbatim; no dependency source code is
vendored here.

| Dependency | License used | Upstream notice retained here |
| --- | --- | --- |
| MiniJinja 3.0.0 | Apache-2.0 | [`minijinja-3.0.0/LICENSE`](minijinja-3.0.0/LICENSE) |
| unicode_names2 1.2.2 software | MIT (chosen from MIT OR Apache-2.0) | [`unicode_names2-1.2.2/LICENSE-MIT`](unicode_names2-1.2.2/LICENSE-MIT) |
| unicode_names2 1.2.2 Unicode 15.1 data | Unicode-DFS-2016 | [`unicode_names2-1.2.2/LICENSE-UNICODE`](unicode_names2-1.2.2/LICENSE-UNICODE) |

The exact unicode_names2 version supplies Unicode 15.1 names and aliases, matching
Python 3.13's `unicode-escape` decoding. MiniJinja is used only for static parsing;
Python Jinja remains the expression evaluator. Dependency upgrades must update
the retained notices and pass the shared parser parity checks.

The texts come from the published crates.io releases: MiniJinja's `LICENSE` and
unicode_names2's `LICENSE-MIT` and `data/LICENSE-UNICODE`. The complete declared
unicode_names2 license expression is `(MIT OR Apache-2.0) AND Unicode-DFS-2016`.
