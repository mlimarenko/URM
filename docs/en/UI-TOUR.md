# URM UI Tour

**English** · [Русский](../ru/UI-TOUR.md)

Every screen below is rendered from the current portal build with synthetic, anonymized data.

## Operational overview (Light & Dark themes)

The operational overview highlights expiring time-bound access grants, inactive accounts, failed runs in the last 24 hours, and active workflow executions.

<p align="center">
  <img src="../assets/overview-light.png" width="1180" alt="URM operational overview in light theme showing expiring access risk and active onboarding run.">
</p>

<p align="center">
  <img src="../assets/overview-dark.png" width="1180" alt="URM operational overview in dark theme.">
</p>

## Visual Process Graph Editor

Build onboarding, access-review, and offboarding automations in the visual DAG constructor or keyboard-accessible list view (`Diagram | List` toggle at every viewport width):

- Author `action`, `condition`, `wait`, `set`, `form`, `approval`, `subflow`, `parallel`, and `join` blocks from the palette or inspector.
- Connect nodes by dragging onto cards, dropping onto edges to split and insert inline, clicking connect ports, or selecting `+ Add after`.
- Validate topology and inputs locally before publishing an immutable workflow revision.

<p align="center">
  <img src="../assets/graph-editor.png" width="1180" alt="URM visual process graph editor with parallel fan-out, concurrent branches, join barrier, and approval gate.">
</p>

## Live Run Graph & Execution Timeline

Open any template run to inspect the chronological step timeline (`Steps`) or switch directly to the read-only execution diagram (`Graph`). Clicking any node jumps straight to the matching step record, inputs/outputs, logs, and pending approval or form waits.

<p align="center">
  <img src="../assets/run-graph.png" width="1180" alt="URM live run graph showing succeeded parallel branches and an active manager approval step.">
</p>
