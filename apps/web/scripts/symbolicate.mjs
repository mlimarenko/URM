#!/usr/bin/env node
// Symbolicates one browser stack frame against the hidden maps preserved in the
// API image (`/app/sourcemaps`). No dependencies: Node's own SourceMap reader.
//
// Usage: node scripts/symbolicate.mjs <maps-dir> <asset.js> <line> <column>
// Line and column are 1-based, as printed by browser consoles.
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { SourceMap } from 'node:module';
import { basename, join, resolve } from 'node:path';

const nodeProcess = globalThis.process;

function fail(message) {
  nodeProcess.stderr.write(`${message}\n`);
  nodeProcess.exit(1);
}

const [mapsDirectory, asset, lineArgument, columnArgument] = nodeProcess.argv.slice(2);
if (!mapsDirectory || !asset || !lineArgument || !columnArgument) {
  fail('usage: node scripts/symbolicate.mjs <maps-dir> <asset.js> <line> <column>');
}
const line = Number.parseInt(lineArgument, 10);
const column = Number.parseInt(columnArgument, 10);
if (!Number.isInteger(line) || line < 1 || !Number.isInteger(column) || column < 1) {
  fail('line and column must be 1-based positive integers');
}

function mapsIn(directory) {
  const found = [];
  for (const entry of readdirSync(directory)) {
    const path = join(directory, entry);
    if (statSync(path).isDirectory()) found.push(...mapsIn(path));
    else if (entry.endsWith('.map')) found.push(path);
  }
  return found;
}

let maps;
try {
  maps = mapsIn(resolve(mapsDirectory));
} catch (error) {
  fail(`cannot read ${mapsDirectory}: ${error.message}`);
}

const assetName = basename(asset);
let selected;
for (const path of maps) {
  let payload;
  try {
    payload = JSON.parse(readFileSync(path, 'utf8'));
  } catch {
    continue;
  }
  const generated = typeof payload.file === 'string' ? basename(payload.file) : '';
  if (generated === assetName || basename(path) === `${assetName}.map`) {
    selected = payload;
    break;
  }
}
if (!selected) fail(`no source map for ${assetName} in ${mapsDirectory}`);

const entry = new SourceMap(selected).findEntry(line - 1, column - 1);
if (!entry) fail(`no mapping for ${assetName}:${line}:${column}`);

const source = entry.originalSource ?? '<unknown>';
const originalLine = (entry.originalLine ?? 0) + 1;
const originalColumn = (entry.originalColumn ?? 0) + 1;
const name = entry.name ? ` (${entry.name})` : '';
nodeProcess.stdout.write(`${source}:${originalLine}:${originalColumn}${name}\n`);
