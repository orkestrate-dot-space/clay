import test from "node:test";
import assert from "node:assert/strict";
import { ClayHost } from "@orkestrate/clay";
import { config, plugin } from "../dist/host/fixture.js";

async function open(t, spec = config) {
  const host = await ClayHost.open(spec);
  t.after(() => host.close());
  return host;
}

test("the same host orders calls across install and removal", async t => {
  const host = await open(t);
  const values = await Promise.all([
    host.invoke("title", "issue"), host.install(plugin),
    host.invoke("title", "issue"), host.inspect(), host.remove(plugin.manifest.name),
    host.invoke("title", "issue"),
  ]);
  assert.equal(values[0], "Fix the build");
  assert.equal(values[1].length, 4);
  assert.equal(values[2], "FIX THE BUILD");
  assert.equal(values[3].active_overlays[0].name, plugin.manifest.name);
  assert.equal(values[3].slots.title.contract_version, "1.0.0");
  assert.match(values[3].active_overlays[0].package_digest, /^sha256:[a-f0-9]{64}$/);
  assert.equal(values[5], "Fix the build");
  await assert.rejects(host.invoke("title", 5), /schema/);
  host.close();
  await assert.rejects(host.inspect(), /closed/);
});

test("admission and load failures preserve last good behavior", async t => {
  const host = await open(t);
  const bad = changes => ({ ...plugin, manifest: { ...plugin.manifest, ...changes } });
  await assert.rejects(host.install(bad({ required_capabilities: [{effect:"write",constraint:null}] })), /capability/);
  await assert.rejects(host.install(bad({ budget: 500 })), /budget/);
  await assert.rejects(host.install({ ...plugin, modules: { ...plugin.modules,
    check: "export default function check(){ return false }" } }), /tests/);
  await assert.rejects(host.install({ ...bad({ tests: [] }), modules: { title: "export default !" } }), /load/i);
  assert.equal(await host.invoke("title", "issue"), "Fix the build");
  assert.deepEqual((await host.inspect()).active_overlays, []);
});

test("parallel effect replies are correlated and failures reach the caller", async t => {
  const spec = {
    ...config,
    slots: { title: { ...config.slots.title,
      source: `export default async function(key, effects) {
        const pair = await Promise.all([effects.lookup(key), effects.lookup("fast")]);
        return pair.join("/");
      }` } },
    effects: { lookup: { ...config.effects.lookup, async handle(key) {
      if (key === "bad") throw new Error("lookup failed");
      if (key !== "fast") await new Promise(resolve => setTimeout(resolve, 30));
      return key;
    } } },
  };
  const host = await open(t, spec);
  assert.equal(await host.invoke("title", "slow"), "slow/fast");
  await assert.rejects(host.invoke("title", "bad"), /lookup failed/);
  assert.equal(await host.invoke("title", "again"), "again/fast");
});

test("missing bridge reports spawn failure", async () => {
  await assert.rejects(ClayHost.open({ ...config, binary: "/nonexistent/clay-host" }), /ENOENT/);
});

test("authoring compiles a standalone package and rejects invalid TS", async t => {
  const { mkdtemp, readFile, writeFile, rm } = await import("node:fs/promises");
  const { execFileSync } = await import("node:child_process");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const source = await mkdtemp(join(tmpdir(), "clay-author-"));
  t.after(() => rm(source, {recursive: true, force: true}));
  const out = join(source, "pkg");
  const manifest = { ...plugin.manifest, tests: [] };
  await writeFile(join(source, "manifest.json"), JSON.stringify(manifest));
  const entry = join(source, "title.ts");
  await writeFile(entry, "export default function title(): number {return 'oops'}");
  const compile = () => execFileSync(process.execPath, ["build-plugin.mjs", source, out], {stdio:"pipe"});
  assert.throws(compile, /TS2322/);
  await writeFile(entry, `import type { Handler } from "@orkestrate/clay/guest";
    const title: Handler<string,string> = key => key.toUpperCase();
    export default title;`);
  compile();
  const host = await open(t);
  await host.install({
    manifest: JSON.parse(await readFile(join(out,"manifest.json"),"utf8")),
    modules: { title: await readFile(join(out,"title.js"),"utf8") },
  });
  assert.equal(await host.invoke("title","issue"), "ISSUE");
});
