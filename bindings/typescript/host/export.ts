// Produce a directory a host can distribute without the SDK or Node runtime.
import { mkdir, writeFile } from "node:fs/promises";
import { plugin } from "./fixture.js";

const out = new URL("../uppercase/", import.meta.url);
await mkdir(out, { recursive: true });
await writeFile(new URL("manifest.json", out), JSON.stringify(plugin.manifest, null, 2));
for (const [name, source] of Object.entries(plugin.modules)) {
  await writeFile(new URL(name + ".js", out), source);
}
