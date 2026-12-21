[Docs](README.md) · [Русский](../ru/forms.md)

# Forms

A catalog form and a late form are typed, closed schemas. The portal renders
launch forms, late forms, action inputs and provider source configuration with
the same `SchemaForm` component, but the accepted subset differs: catalog and
late forms use the flat subset below, while action inputs and source
configuration are provider-declared schemas validated by the server.

The server accepts only the subset documented here; arbitrary JSON Schema
keywords are refused rather than ignored.

## Catalog forms

The catalog lives under Processes, on the Forms tab. A form has a technical name
(slug) and one current record with a positive `revision` and a `published` flag.
Editing a published schema turns the form into a draft. Schemas already pinned
in a process or accepted in a request stay unchanged.

A process references a catalog form by name in `launch_form` or in a `form`
node. Publication resolves the reference inside the publication transaction and
stores the schema with its origin revision; an unpublished or missing form is
refused. The catalog is never re-read while a run waits, so republishing it
cannot change a published process or an answered request.

## Launch form

The launch form is either inline or a catalog reference:

```json
{ "kind": "catalog", "name": "onboarding" }
```

```json
{
  "kind": "inline",
  "schema": {
    "type": "object",
    "title": "Запуск",
    "properties": {},
    "required": [],
    "additionalProperties": false
  }
}
```

Publication requires an explicit definition, including for an empty form. A
draft may omit it. The inline schema is not given an invented catalog identity.
`execution_manifest.launch_form_origin` records `{kind:"inline"}` or
`{kind:"catalog",name,revision}`; late forms record the same shape under
`late_form_origins`, with keys matching `late_forms`. Incomplete or
incompatible origins are refused, not repaired from the current catalog.

`GET /api/templates/{name}/run-form` returns
`{state:"ready",revision,schema}` with the pinned schema and the current
process revision. There is no `fields` list in the response and a draft cannot
run. Launching, dry run, preflight and schedule creation require that
`expected_revision`.

## Late form node

A `form` node uses the same definition vocabulary and the same flat schema
subset. The answer belongs to the run's initiator:

- `GET /api/runs/{id}/forms/{wait_id}` returns the pinned schema and current
  state with secret values removed;
- `POST /api/runs/{id}/forms/{wait_id}` accepts
  `{revision, submission_id, values}` from the principal recorded as the
  immutable request owner and re-checks that principal's current `runs.start`.

Neither route lets an administrator substitute for the initiator. A declared
secret field is sealed by the API; run history, logs and Temporal carry only
non-secret values and API-minted references. A secret form field can only feed
a direct classified secret action input.

The portal keeps an unsent answer in memory only, isolated by run and wait.
An unchanged retry after an unknown network outcome reuses the same
`submission_id` and revision; a changed answer gets a new identity, and `409`
does not replace an accepted answer. A reload restores the wait from the API,
not a secret draft. Accepted answers are not editable; a finished wait and
cleaned run data answer `410`.

`prefill` supplies rendered starting values for non-secret declared fields; its
literal values must fit the declared type. `checks` names up to 32 pinned
read-only form-check actions with optional `when` and `inputs`. Checks run after
the answer is accepted, read only non-secret `answer.*` fields, and return
bounded issues with an input pointer and one reason code: `occupied`, `invalid`
or `unavailable`. A failed check keeps the wait open.

The optional `timeout` is a positive literal duration (`P7D`, `PT72H`, `2h`).
Without it the wait has no deadline. Expiry or loss of the initiator's
permission fails the step and run without compensation. Answers are kept until
manual cleanup; see [operations](operations.md).

## Schema

The root is a flat object schema: `type: "object"`, a `title`, `properties`, a
`required` array and `additionalProperties: false`. `description` is optional.

| Editor control | Property schema |
| --- | --- |
| Text | `type: "string"` |
| Email | `type: "string", format: "email"` |
| Date | `type: "string", format: "date"` |
| Secret | `type: "string", format: "password", writeOnly: true` |
| Choice | `type: "string", enum: [...]` |
| Multiple values | `type: "array", items: {"type": "string"}, uniqueItems: true` |
| Checkbox | `type: "boolean"` |
| Number | `type: "number"` |
| Integer | `type: "integer"` |

Each property has a `title`; `description` and a typed `default` are optional.
`false`, `0` and `[]` are values, not an absent default, and a default is
validated against its own property schema. A secret cannot have a default or a
list of choices, and the schema never stores secret answers.

Property names match `[A-Za-z_][A-Za-z0-9_]*` and are at most 80 characters.
A form's technical name is a slug of at most 80 characters. A title is at most
160 characters and a description at most 1000. One schema holds at most 100
fields and 64 KiB of serialized JSON. Nested objects, `$ref` and unsupported
schema keys are refused.

A string list is `type: "array"` with `items: {"type":"string"}` and
`uniqueItems: true`. Items may carry a string `enum`, `x-urm-enum-labels` and
one registry format: `urm-person-id`, `urm-account-id` or `urm-group-id`.
`minItems` and `maxItems` are integers from 0 to 100, and no list accepts more
than 100 elements even without `maxItems`. A default is a list of unique strings
that satisfies the enum and bounds. Required means the key is present: `[]` is
valid when `minItems` allows it. Secret lists are refused.

## Value types

Submitted values are strings, booleans, finite numbers or flat string lists.
`false`, `0` and `[]` keep their types. Nested objects, nested lists and `null`
are not supported. The API applies defaults and checks required fields, formats,
enums, bounds and unknown fields against the pinned schema; the worker repeats
the defensive check on intake.

## Annotations

### Order

Root `x-urm-order` names every property exactly once, without unknown names.
Order and labels are frozen with the schema at publication and are not re-read
from the catalog at launch.

### Conditional visibility

`x-urm-visible-if` on a property accepts exactly `field`, `operator` and
`literal`:

```json
{"field":"enabled","operator":"==","literal":true}
```

`field` names a declared property of the same form; it is not a path or a graph
output. This is a closed typed comparison, not Jinja:

| Controller type | Operators | Literal type |
| --- | --- | --- |
| string | `==`, `!=` | string |
| boolean | `==`, `!=` | boolean |
| integer | `==`, `!=`, `>`, `>=`, `<`, `<=` | safe integer |
| number | `==`, `!=`, `>`, `>=`, `<`, `<=` | finite number |
| string list | `in`, `not in` | string, tested for membership |

A literal must belong to the controller's enum when one exists (or to
`items.enum` for a list). Integer controllers and their literals stay within
`[-9007199254740991, 9007199254740991]`. A `number` is compared as a finite
binary64 value. `secret://` is forbidden in a literal. A secret field may have a
visibility condition but cannot be a controller.

Without a condition a field is visible. Without an accepted controller value
every comparison is false, including `!=` and `not in`, so dependent fields stay
hidden and their defaults are not applied. Cycles, direct or indirect, are
refused at schema validation.

### Conditional requiredness

`x-urm-required-if` narrows one existing `required` entry with the same typed
comparison:

```json
{"field":"notify_email","operator":"!=","literal":""}
```

It is allowed only on a property already listed in `required`, and its
controller must be a declared non-secret field of the same form. A false
comparison accepts a missing value; a true one applies the ordinary
requirement. The annotation neither hides the field nor replaces
`x-urm-visible-if`.

The API, worker and portal evaluate controllers before dependent fields,
regardless of property order. A visible field uses the submitted value or its
default, then constraints and `required` are checked. A hidden field is free of
`required`, is absent from the accepted answer and receives no default. Sending
a hidden field's key rejects the whole answer; hidden values are not silently
removed.

The worker lowers an operator into a fixed expression of the existing
`ExpressionEngine.condition` with both operands passed as context values; the
field name and literal are never interpolated into expression source. API and
browser implement only this typed comparison. Pinned schemas without the
keyword stay valid, and `schema_version` does not change.

### Labels, sources and computed text

`x-urm-enum-labels` labels a string enum, including `items.enum`. It is a list
of exactly the enum's length and order. Labels are non-blank after trimming, free
of control characters and at most 160 Unicode code points. Execution uses the
enum value, never the label; the author supplies the options explicitly.

`x-urm-source-kind` is allowed only on a string property and names the source
kind it accepts: a concrete kind such as `access.github` or a family with `.*`
such as `mail.*`, `directory.*` or `notify.*`. Lowercase dot-separated segments,
at most 100 characters. The portal offers only matching configured sources, and
the value is a source UUID; the name is only a label. At launch the API checks
that the UUID exists and has that kind, under the existing source-read
permission. The annotation does not grant rights. A single eligible source may
be selected automatically; several require an explicit choice. Defaults must be
UUIDs, never source names.

For a string field named `source` or `*_source` without an enum or the
annotation, the portal offers all available sources and the API checks existence
without a kind filter.

`x-urm-compute` gives a string property a computed default, a template over
declared non-secret fields of the same form with the filters `translit`,
`lower`, `upper`, `slug` and `first`:

```json
{"type": "string", "title": "Login", "x-urm-compute": "{{ given_name | translit | first | lower }}.{{ surname | translit | lower }}"}
```

The portal recomputes when a referenced field changes and keeps manual input;
clearing the field restores the computed value. Chains are allowed until a
cycle or a user override appears. The server validates the template at
publication but does not compute it; the run receives an ordinary value.

`x-urm-multiline` is a boolean allowed only on a string property: the portal
renders a textarea without changing the type or its checks.

`x-urm-single` is a boolean allowed only on a string property with entity
selection: the portal allows one value. It does not change the schema type, so
the API and worker still accept and validate a string.

`x-urm-managed-group-source: "source"` binds a scalar `urm-group-id` field
to the required `source` field of kind `idp.keycloak`. Only managed groups
from that source are listed. Changing the source clears the selection.

`x-urm-role-groups` maps role values to one or more catalog group names on a
string group property. Its keys must belong to the `role` field's enum; values
are non-blank, free of control characters, at most 300 characters, and a list
holds at most 16 names, with at most 32 roles. The hint applies only after the
operator explicitly selects a source. A DN matches a group's full external ID;
a name or CN must identify exactly one group in that source. An ambiguous match
requires manual selection, and a single unrelated search result is not a match.
For a string field, the first unambiguous group in the author's order wins.
This is an author hint, not an authorization check: the chosen UUID still passes
registry admission and the source and grant checks of the action owner. Changing
the role or source replaces the automatic value with the new unambiguous result
or clears it.

`readOnly: true` marks a non-secret field as display only. It is a UI hint, not
a permission or server-side immutability guard; processes must take a mutation
target from a trusted step output, not from the displayed copy. `readOnly` takes
a boolean and cannot be combined with a secret field.

### Registry identifiers

A field declares its entity type explicitly, independently of its name:

```json
{
  "subject": {"type": "string", "title": "Person", "format": "urm-person-id"},
  "reviewers": {
    "type": "array",
    "title": "Participants",
    "items": {"type": "string", "format": "urm-person-id"},
    "uniqueItems": true,
    "maxItems": 10
  }
}
```

| Format | Value | Permission to choose and accept an ID |
| --- | --- | --- |
| `urm-person-id` | `person.id` | `people.read` |
| `urm-account-id` | `account.id` | `people.read` |
| `urm-group-id` | `directory_group.id` | `access.manage` |

The value is the URM record UUID, never a name, login, DN or provider ID. An
array carries its format only in `items`. Defaults and submitted answers pass the
same UUID, type, enum and bound checks. A registry identifier cannot be secret.
The portal uses a single-value picker for a string and a multi-value picker for
a list; a list is never expanded into several runs.

At new value intake the API re-checks the initiator's current permission and the
existence of every supplied UUID, including defaults, for launch, preflight, dry
run, schedule creation and firing, late forms and new subflows. Labels and the
frontend context are not proof of access. This check gives no additional rights
and does not replace the action owner's checks of the account/group relation,
source, external existence or mutation eligibility.

## Launch checks

A process body may declare top-level `launch_checks`: up to 32 entries with a
unique lowercase `id` of at most 80 characters, a declared string `field` and a
closed `kind` of `account_login` or `account_mail`:

```json
[
  { "id": "login_taken", "field": "login", "kind": "account_login" },
  { "id": "mail_taken", "field": "mail", "kind": "account_mail" }
]
```

`POST /api/templates/{name}/preflight` checks values against the synchronized
URM registry of accounts and mailboxes. It creates no request, run or journal
entry and calls neither AD nor SMTP. Live directory and mailbox checks stay in
the process's late form and run before account creation, so preflight is an
early warning and the late form makes the final decision.

## Catalog API and concurrency

All methods require `templates.publish`.

| Method | Result |
| --- | --- |
| `GET /api/forms?limit=20&offset=0` | Catalog page `{items, total}` |
| `POST /api/forms` with `{name, schema}` | Form and first draft |
| `GET /api/forms/{name}` | Current form with revision and published flag |
| `PUT /api/forms/{name}` with `{expected_revision, schema}` | Replace the current schema |
| `DELETE /api/forms/{name}` | Delete the current form |
| `POST /api/forms/{name}/publish` with `{expected_revision}` | Publish the current form |

Creation starts at `revision: 1`. Update and publish require a matching
`expected_revision`; an effective change increments the revision and a no-op
does not. Editing a published schema clears `published`. A mismatch returns
`409`, and a client must not retry with a new revision on its own: that would
overwrite someone else's edit. An unknown form returns `404`; an invalid schema
returns `422` with the violations.

Successful changes write an audit event in the same transaction, naming the
acting user and the form's technical name, never the schema or preview answers.

The API accepts `minLength`/`maxLength` for strings and `minimum`/`maximum` for
numbers; the editor preserves them while other fields change, and defaults are
validated against them.

## Source configuration schemas

A provider declares its connection fields in `config_schema`; the source dialog
renders them with the same `SchemaForm`. The form vocabulary above applies,
including `format: "urm-secret-ref"` for fields that name a stored secret. The
value is the secret's name, never its value. The API validates the submitted
configuration against the provider's schema, and a secret reference must exist.

Source configuration is not a catalog form: it is not published, revised or
pinned as a process form, and it is stored on the source record. A schema the
renderer cannot represent is refused rather than partially rendered:
`additionalProperties: true`, composition keywords and unknown constructs do
not silently drop fields.

## Not supported

Arbitrary JSON Schema is not a form contract. `$ref`, nested objects,
`allOf`/`oneOf` composition, `patternProperties`, `if`/`then`/`else`,
`$dynamicRef` and similar keywords are outside the accepted subset. A schema
using them is rejected, not interpreted.
