import { execFile } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { afterEach, describe, expect, it } from 'vitest';

const run = promisify(execFile);
const temporaryDirectories: string[] = [];

afterEach(async () => {
  await Promise.all(
    temporaryDirectories.splice(0).map((directory) => rm(directory, { recursive: true })),
  );
});

describe('OpenAPI schema generator', () => {
  // Тест запускает генератор отдельным процессом, поэтому его стоимость зависит
  // от загрузки машины: пять секунд по умолчанию ниже реального времени под
  // нагрузкой. Утверждения не меняются — увеличен только запас времени.
  it(
    'renames generated declaration and reference identifiers without changing schema property names',
    { timeout: 60_000 },
    async () => {
      const directory = await mkdtemp(join(tmpdir(), 'urm-openapi-generator-'));
      temporaryDirectories.push(directory);
      const input = join(directory, 'openapi.json');
      const output = join(directory, 'schema.ts');
      await writeFile(
        input,
        JSON.stringify({
          openapi: '3.1.0',
          info: { title: 'test', version: '1' },
          paths: {
            '/records': {
              get: {
                operationId: 'list_records',
                responses: {
                  200: {
                    description: 'ok',
                    content: {
                      'application/json': {
                        schema: { $ref: '#/components/schemas/DirectoryRecord' },
                      },
                    },
                  },
                },
              },
            },
          },
          components: {
            schemas: {
              DirectoryRecord: {
                type: 'object',
                properties: { paths: { type: 'string' } },
              },
              Answers: {
                type: 'object',
                additionalProperties: {
                  anyOf: [
                    { type: 'string' },
                    { type: 'boolean' },
                    { type: 'number' },
                    { type: 'array', items: { type: 'string' } },
                  ],
                },
              },
            },
          },
        }),
      );

      await run(
        process.execPath,
        ['scripts/generate-openapi.ts', '--input', input, '--output', output],
        {
          cwd: process.cwd(),
        },
      );

      const schema = await readFile(output, 'utf8');
      expect(schema).toContain('export interface Paths');
      expect(schema).toContain('export interface Components');
      expect(schema).toContain('interface Operations');
      expect(schema).toContain("get: Operations['list_records'];");
      expect(schema).toContain("'application/json': Components['schemas']['DirectoryRecord'];");
      expect(schema).toContain('paths?: string;');
      expect(schema).toContain('type FormAnswerValue = string | boolean | number | string[];');
      expect(schema).toContain('[key: string]: FormAnswerValue;');
    },
  );
});
