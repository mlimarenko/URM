import { mkdir, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import openapiTS, { astToString } from 'openapi-typescript';
import { format, resolveConfig } from 'prettier';
import ts from 'typescript';

const generatedTypeNames = new Map([
  ['paths', 'Paths'],
  ['components', 'Components'],
  ['operations', 'Operations'],
]);

const { values } = parseArgs({
  options: {
    input: { type: 'string' },
    output: { type: 'string' },
  },
});

const input = resolve(values.input ?? process.env.OPENAPI_INPUT ?? '../api/openapi.json');
const output = resolve(
  values.output ?? process.env.OPENAPI_OUTPUT ?? 'src/api/generated/schema.ts',
);

function isEmptyRecordAlias(node: ts.TypeAliasDeclaration): boolean {
  const type = node.type;
  if (
    !ts.isTypeReferenceNode(type) ||
    !ts.isIdentifier(type.typeName) ||
    type.typeName.text !== 'Record'
  ) {
    return false;
  }
  const [keyType, valueType] = type.typeArguments ?? [];
  return (
    keyType?.kind === ts.SyntaxKind.StringKeyword && valueType?.kind === ts.SyntaxKind.NeverKeyword
  );
}

function isFormAnswerUnion(node: ts.Node): node is ts.UnionTypeNode {
  if (!ts.isUnionTypeNode(node) || node.types.length !== 4) return false;
  const kinds = new Set(node.types.map((type) => type.kind));
  return (
    kinds.has(ts.SyntaxKind.StringKeyword) &&
    kinds.has(ts.SyntaxKind.BooleanKeyword) &&
    kinds.has(ts.SyntaxKind.NumberKeyword) &&
    node.types.some(
      (type) => ts.isArrayTypeNode(type) && type.elementType.kind === ts.SyntaxKind.StringKeyword,
    )
  );
}

function renameSchemaTypeReferences(schema: ts.Node[]): ts.Node[] {
  let answerUnion: ts.UnionTypeNode | undefined;
  const result = ts.transform(schema, [
    (context) => {
      const visit: ts.Visitor = (node) => {
        const visited = ts.visitEachChild(node, visit, context);
        if (isFormAnswerUnion(visited)) {
          answerUnion ??= visited;
          return ts.factory.createTypeReferenceNode('FormAnswerValue');
        }
        if (ts.isTypeReferenceNode(visited) && ts.isIdentifier(visited.typeName)) {
          const renamedTypeName = generatedTypeNames.get(visited.typeName.text);
          if (renamedTypeName === undefined) return visited;
          return ts.factory.updateTypeReferenceNode(
            visited,
            ts.factory.createIdentifier(renamedTypeName),
            visited.typeArguments,
          );
        }
        return visited;
      };
      return (node) => ts.visitNode(node, visit) ?? node;
    },
  ]);
  const renamed = [...result.transformed];
  result.dispose();
  if (answerUnion)
    renamed.unshift(
      ts.factory.createTypeAliasDeclaration(undefined, 'FormAnswerValue', undefined, answerUnion),
    );
  return renamed;
}

await mkdir(dirname(output), { recursive: true });
const ast = await openapiTS(pathToFileURL(input), { alphabetize: true });
const withoutExport = (modifiers: readonly ts.ModifierLike[] | undefined) =>
  modifiers?.filter((modifier) => modifier.kind !== ts.SyntaxKind.ExportKeyword);
const schema = ast.flatMap((node) => {
  if (
    ts.isTypeAliasDeclaration(node) &&
    ['$defs', 'webhooks'].includes(node.name.text) &&
    isEmptyRecordAlias(node)
  ) {
    return [];
  }
  const renamedDeclaration = ts.isInterfaceDeclaration(node)
    ? generatedTypeNames.get(node.name.text)
    : undefined;
  if (ts.isInterfaceDeclaration(node) && renamedDeclaration !== undefined) {
    return [
      ts.factory.updateInterfaceDeclaration(
        node,
        node.name.text === 'operations' ? withoutExport(node.modifiers) : node.modifiers,
        ts.factory.createIdentifier(renamedDeclaration),
        node.typeParameters,
        node.heritageClauses,
        node.members,
      ),
    ];
  }
  return [node];
});
const formattedSchema = await format(astToString(renameSchemaTypeReferences(schema)), {
  ...(await resolveConfig(output, { config: resolve('.prettierrc.json') })),
  filepath: output,
});
await writeFile(output, formattedSchema);
