# Clay for TypeScript

Use Node 22 or newer. Plugin authors need only npm and Node. Embedding Clay in a Node application also requires the Rust host.

## Install

```sh
npm install https://github.com/orkestrate-dot-space/clay/releases/download/v0.1.0/orkestrate-clay-0.1.0.tgz
npx clay-plugin ./my-plugin ./compiled-plugin
```

The input directory needs a manifest and TypeScript modules for the target product. Choose a new output directory. Compilation does not run the Plugin. For a Codemode Plugin, verify the result with `codemode plugin check ./compiled-plugin`.

## Build the Node host

The npm package includes the matching Rust sources and lockfile. Installation runs no build scripts. To embed Clay, install stable Rust and a C toolchain and build the host once after installing or updating the package.

```sh
native=node_modules/@orkestrate/clay/dist/native
cargo build --release --locked --manifest-path "$native/Cargo.toml" --target-dir "$native/target" -p clay-node-host
```

`ClayHost.open` finds the resulting binary automatically. For deployments with read-only dependencies, build it during packaging and provide the absolute path in `HostConfig.binary`.

## Run the repository examples

From `bindings/typescript` in a Clay checkout with Node, npm and stable Rust, run

```sh
npm ci --ignore-scripts
npm test
npm run demo
npm run example:plugin
```

The demo prints `Fix the build`, `FIX THE BUILD`, then `Fix the build`. The final command writes an example package under `dist/uppercase/` for the sample host's `title` Slot. It contains a manifest and JavaScript modules. It is specific to the title product.

## Write a Plugin

Copy the [guest project](https://github.com/orkestrate-dot-space/clay/blob/main/bindings/typescript/examples/tsconfig.json) and start with [title.ts](https://github.com/orkestrate-dot-space/clay/blob/main/bindings/typescript/examples/plugins/title.ts). Use type-only imports from `@orkestrate/clay/guest` for `Handler`, `Previous`, `Manifest` and `Grant`. Give `clay:prev` the target Slot's signature in a [declaration file](https://github.com/orkestrate-dot-space/clay/blob/main/bindings/typescript/examples/imports.d.ts). TypeScript erases type imports. The runtime supplies the previous layer.

```ts
import type { Handler } from "@orkestrate/clay/guest";
import previous from "clay:prev";

const title: Handler<string, string> = async key => (await previous(key)).toUpperCase();
export default title;
```

Guest compilation targets ES2020 with no DOM or Node globals. Module IDs match file paths without `.js`. Use bare helper IDs and keep helper and test modules in the package. There is no npm resolver in QuickJS. Compile all modules, declare the exact target schemas and include tests. For Codemode, begin with `codemode plugin new <dir> --slot discover`, keep the generated product manifest and run `codemode plugin check <dir>` on your emitted directory before installing.

## Package a Plugin for another product

Run `npx clay-plugin <source-dir> <new-output-dir>` in your project. This command only requires Node and npm. Put a product-specific manifest and TypeScript sources in the input directory. Use filenames such as `discover.ts`, `narrow.ts`, `prev.d.ts` and `test/check.ts`. The compiler checks types without executing your modules, preserves module IDs, and copies the manifest. Start with a fresh output directory each time. Only TypeScript sources are compiled. The host still performs admission and activation.

For example, with the two repositories checked out side by side and the Codemode CLI on your path, run

```sh
work=$(mktemp -d)
npm run plugin -- ../../../codemode/examples/discover/exact "$work/exact"
codemode --state-dir "$work/state" plugin check "$work/exact"
codemode --state-dir "$work/state" plugin install "$work/exact"
```

The host example sets `contract_version` on its title Slot. Plugin manifests can require a product and Slot versions via `compatibility`. Inspection returns those fields and each active package digest. The Rust host API currently owns contract test suites. The Node bridge uses ordinary admission without a host suite.

## Embed in a Node application

For development in the Clay checkout, `npm run build` builds the debug host and TypeScript package. For an npm installation use the release build above.

```ts
import { ClayHost, type HostConfig, type Plugin } from "@orkestrate/clay";

async function preview(config: HostConfig, plugin: Plugin) {
  const host = await ClayHost.open(config);
  try {
    const checks = await host.install(plugin);
    const title = await host.invoke("title", "issue");
    const snapshot = await host.inspect();
    await host.remove(plugin.manifest.name);
    return { checks, title, snapshot };
  } finally {
    host.close();
  }
}
```

[Host configuration](https://github.com/orkestrate-dot-space/clay/blob/main/bindings/typescript/host/fixture.ts) supplies JavaScript source as strings, grants, limits per Slot and typed callbacks. Never import guest code into Node. The Rust child owns QuickJS, admission, activation and removal. Requests use private JSON lines over pipes. Use JSON values and safe integers at the boundary. Commands execute in order. Effect callbacks can overlap and finish out of order. A callback must avoid awaiting another command on its own host.

One child serves one in-memory host. Persist approved packages in your application and reinstall them on restart. Rust defaults apply to guest execution. Closing a host or reaching a guest deadline cannot revoke already-started external operations. Validate callback inputs and outputs and set timeouts in your own services. See [host responsibilities](https://github.com/orkestrate-dot-space/clay/blob/main/docs/trust.md).
