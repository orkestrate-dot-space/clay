#!/usr/bin/env node
// Compile guest code as data. Do not import or execute a Plugin's entry points.
import { readFile, mkdir, writeFile } from "node:fs/promises";
import { resolve, dirname, join, relative, isAbsolute } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const [, , input, output] = process.argv;
if (!input || !output) throw new Error("Usage: clay-plugin <source-dir> <new-output-dir>");
const root = resolve(input);
const manifest = await readFile(join(root, "manifest.json"), "utf8");
const { replaces, extends: extend, tests = [] } = JSON.parse(manifest);
const sources = ts.sys.readDirectory(root, [".ts"], ["node_modules"], ["**/*.ts"]);
const program = ts.createProgram(sources, {
  rootDir: root,
  outDir: resolve(output),
  target: ts.ScriptTarget.ES2020,
  module: ts.ModuleKind.ES2020,
  moduleResolution: ts.ModuleResolutionKind.Bundler,
  types: [], lib: ["lib.es2020.d.ts"], strict: true, noEmitOnError: true,
  paths: {
    "@orkestrate/clay/guest": [fileURLToPath(new URL("./dist/guest.d.ts", import.meta.url))],
    "*": [join(root, "*")],
  },
});
const files = new Map();
const emitted = program.emit(undefined, (path, text) => {
  const name = relative(resolve(output), path).replaceAll("\\", "/");
  if (isAbsolute(name) || name.startsWith("../") || !name.endsWith(".js")) {
    throw new Error("Unexpected compiler output " + name);
  }
  files.set(name, text);
});
if (emitted.emitSkipped) {
  const diagnostics = ts.getPreEmitDiagnostics(program);
  console.error(ts.formatDiagnostics(diagnostics.length ? diagnostics : emitted.diagnostics, {
    getCanonicalFileName: path => path,
    getCurrentDirectory: process.cwd,
    getNewLine: () => "\n",
  }));
  process.exit(1);
}
for (const id of [replaces ?? extend, ...tests]) {
  if (!files.has(id + ".js")) throw new Error("Missing module " + id);
}
// Require a new directory so old helpers can never enter the next package.
await mkdir(resolve(output));
for (const [name, source] of files) {
  const path = resolve(output, name);
  await mkdir(dirname(path), { recursive: true });
  await writeFile(path, source);
}
await writeFile(join(output, "manifest.json"), manifest);
