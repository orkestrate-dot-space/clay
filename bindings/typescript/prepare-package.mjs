// Ship a self-contained, source-only bridge. No install hooks or platform binaries.
import { cpSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";

const root = "dist/native";
const members = ["bindings/typescript/bridge", "crates/clay-core", "crates/clay-isolate-quickjs"];
rmSync(root, { recursive: true, force: true });
mkdirSync(root, { recursive: true });
for (const dir of members) {
  for (const item of ["Cargo.toml", "src"]) {
    cpSync(join("../..", dir, item), join(root, dir, item), { recursive: true });
  }
}
cpSync("../../LICENSE", "dist/LICENSE");
cpSync("../../Cargo.lock", join(root, "Cargo.lock"));
writeFileSync(join(root, "Cargo.toml"),
  '[workspace]\nresolver = "2"\nmembers = ' + JSON.stringify(members) + "\n");
// Prune the checkout's unrelated workspace members, preserving dependency pins.
execFileSync("cargo", ["metadata", "--format-version", "1", "--offline", "--filter-platform",
  execFileSync("rustc", ["-vV"], {encoding:"utf8"}).match(/^host: (.+)$/m)[1]],
  { cwd: root, stdio: ["ignore", "ignore", "inherit"] });
