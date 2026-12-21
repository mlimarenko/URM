# URM UI Tour

**English** · [Русский](../ru/UI-TOUR.md)

Screenshots use synthetic data.

The user menu in the header holds the account role, language choice (**Русский** / **English**), the light/dark theme switch and **Sign out**. Language and theme choices are saved in the browser.

## From a person to an action

In **People**, find the person and verify their account. Choose **Grant access**. If several accounts are available, choose one, select groups and set a common expiry, then choose **Review selection**; use **Edit selection** to change rows or confirm. Each group starts its own `access-grant` request, and acceptance is not yet a grant. [Check each assignment](access.md#grant-several-memberships-to-one-person).

**History** summarizes access outcomes and lists grant rows with grant time, recipient, group and account, source, requester, outcome and separate revocation request time. With `access.read` and `audit.read`, **Events** shows exact person-linked changes with group and source; when an event is linked to a run and you have `runs.read`, choose **Open run** to inspect its steps. An empty event list does not mean the person has no access.

Use **Start a process** to search by title or code. For a new hire, choose `onboarding` for a directory or `keycloak-onboarding` for managed Keycloak groups, check the inputs and run. For managed departures, open `keycloak-offboarding` or `ad-offboarding` from the person or account card or in **Processes**, verify the person, account and source and confirm. If a run is waiting for confirmation, open it in **Runs**, verify the details and submit the answer. Do not start a duplicate run while waiting.

Operators with `runs.start` can open published launch forms without editor privileges. Before creating AD users, the administrator must configure [ADWS](adws.md), an explicit `user_create_enabled` policy and collection-level `user/create` authority for the necessary attributes. A successful LDAP sync alone does not establish these prerequisites.

For retirement (archival), review current assignments and close access with a revocation or managed offboarding process first. Once access is closed, use the person's menu to confirm retirement. Check both the workflow outcome and the account state in the source.

## Operational overview (Light & Dark themes)

The operational overview highlights expiring time-bound access grants, inactive accounts, failed runs in the last 24 hours, and active workflow executions.

<p align="center">
  <img src="../assets/overview-light.png" width="1180" alt="URM operational overview in light theme showing expiring access risk and active onboarding run.">
</p>

<p align="center">
  <img src="../assets/overview-dark.png" width="1180" alt="URM operational overview in dark theme.">
</p>

## Visual Process Graph Editor

In **Processes**, create a new draft with a unique name. The draft starts with one **Initial values** block; configure it and use **Add after** or **Add block** to continue the sequence. Connect detached palette blocks to the start. Use **Validate** and select a diagnostic to locate its block or edge, save changes and publish. Process outputs and notifications are under **Additional settings**.

Build onboarding, access-review, and offboarding automations on wide screens in the visual DAG constructor or keyboard-accessible list view (`Diagram | List`). Narrow screens show the read-only diagram together with the block list, palette dialog and inspector sheet.

- Author `action`, `condition`, `wait`, `set`, `form`, `approval`, `subflow`, `parallel`, and `join` blocks from the palette and configure them in the inspector.
- Blocks are arranged automatically. Connect blocks by dragging from a port, dragging a palette block onto a card, or selecting a block and choosing **Connect**; drop a palette block onto an edge to split it. Click a line or its label to inspect the transition. Open **Legend** for the symbols used in the diagram; the toolbar also has zoom, fit, search, minimap and undo/redo.
- Validate topology and inputs locally before publishing an immutable workflow revision.

<p align="center">
  <img src="../assets/graph-editor.png" width="1180" alt="URM visual process graph editor with parallel fan-out, concurrent branches, join barrier, and approval gate.">
</p>

## Live Run Graph & Execution Timeline

Open any run to inspect the chronological step timeline (**Steps**) or switch to the read-only execution diagram (**Graph**). Clicking a node switches to **Steps** and selects the matching step record with inputs/outputs, logs, and pending approval or form waits.

<p align="center">
  <img src="../assets/run-graph.png" width="1180" alt="URM live run graph showing succeeded parallel branches and an active manager approval step.">
</p>
