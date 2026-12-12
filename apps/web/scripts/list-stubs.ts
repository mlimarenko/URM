import { readdir, readFile } from 'node:fs/promises';
import { join, relative } from 'node:path';

interface Stub {
  kind: string;
  file: string;
  line: number;
  text: string;
}
const root = process.cwd();

async function scan(directory: string): Promise<Stub[]> {
  const entries = await readdir(directory, { withFileTypes: true });
  const results = await Promise.all(
    entries.map(async (entry) => {
      const path = join(directory, entry.name);
      if (entry.isDirectory()) return scan(path);
      if (!/\.(?:ts|tsx)$/.test(entry.name)) return [];
      const content = await readFile(path, 'utf8');
      return content.split(/\r?\n/).flatMap((text, index) => {
        const match = /URM-STUB\((api|gap|dev)\)/.exec(text);
        return match?.[1]
          ? [{ kind: match[1], file: relative(root, path), line: index + 1, text: text.trim() }]
          : [];
      });
    }),
  );
  return results.flat();
}

const stubs = [...(await scan(join(root, 'src')))];
stubs.sort(
  (a, b) => a.kind.localeCompare(b.kind) || a.file.localeCompare(b.file) || a.line - b.line,
);
console.log(JSON.stringify(stubs, null, 2));
