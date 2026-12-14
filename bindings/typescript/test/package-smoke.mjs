// Exercise the published files only, outside the repository and its node_modules.
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const cwd = mkdtempSync(join(tmpdir(), "clay-consumer-"));
const npm = (...args) => execFileSync(process.execPath, [process.env.npm_execpath, ...args],
  {cwd, stdio:"inherit"});
try {
  const tar = execFileSync(process.execPath, [process.env.npm_execpath, "pack", "--silent",
    "--pack-destination", cwd], {encoding:"utf8"}).trim().split("\n").at(-1);
  const write = (name, data) => writeFileSync(join(cwd, name), data);
  write("package.json", '{"private":true,"type":"module"}');
  npm("install", "--ignore-scripts", "--no-audit", "--no-fund", "./" + tar);
  mkdirSync(join(cwd,"src"));
  const contract = { input_schema:{type:"string"}, output_schema:{type:"string"} };
  write("src/manifest.json", JSON.stringify({...contract, name:"title/upper", version:"1.0.0",
    replaces:"title", required_capabilities:[], tests:["check"],
    compatibility:{product:"titles",slots:{title:"^1.0.0"}}}));
  write("src/title.ts", 'import type { Handler } from "@orkestrate/clay/guest";\n' +
    'const title: Handler<string,string> = key => key.toUpperCase(); export default title;');
  write("src/check.ts", "export default function check() { return true; }");
  npm("exec","--offline","--","clay-plugin","src","out");
  const native = "node_modules/@orkestrate/clay/dist/native";
  execFileSync("cargo",["build","--locked","--release","--manifest-path",native+"/Cargo.toml",
    "--target-dir",native+"/target","-p","clay-node-host"],{cwd,stdio:"inherit"});
  write("run.mjs", `
    import { ClayHost } from "@orkestrate/clay";
    import { readFileSync } from "node:fs";
    import assert from "node:assert/strict";
    const host = await ClayHost.open({name:"titles",version:"1.0.0",slots:{title:{
      ...${JSON.stringify(contract)},contract_version:"1.0.0",grants:[],budget_ceiling:1,
      source:"export default function title(key) { return key; }"
    }}});
    try {
      const read = name => readFileSync("out/"+name,"utf8");
      assert.equal(await host.invoke("title","hello"),"hello");
      await host.install({manifest:JSON.parse(read("manifest.json")),
        modules:{title:read("title.js"),check:read("check.js")}});
      assert.equal(await host.invoke("title","hello"),"HELLO");
      console.log("Packed compiler and host passed");
    } finally { host.close(); }
  `);
  execFileSync(process.execPath,["run.mjs"],{cwd,stdio:"inherit"});
} finally {
  rmSync(cwd,{recursive:true,force:true});
}
