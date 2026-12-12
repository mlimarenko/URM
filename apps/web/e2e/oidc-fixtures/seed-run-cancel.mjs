#!/usr/bin/env node
// Seed one running, not-yet-cancelled run per Playwright viewport. Re-running
// the seed or the owning test restores its own fixture; the worker is absent.
import { resetCancelRun } from './run-cancel-fixture.mjs';

try {
  await resetCancelRun('desktop');
  await resetCancelRun('narrow');
  console.log('cancel-run fixtures seeded: 2');
} catch (error) {
  console.error(error);
  process.exitCode = 1;
}
