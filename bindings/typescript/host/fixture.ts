import type { HostConfig, Plugin } from "@orkestrate/clay";
import { readFile } from "node:fs/promises";

const source = (path: string) => readFile(new URL("../examples/" + path + ".js", import.meta.url), "utf8");
const contract = { input_schema: { type: "string" }, output_schema: { type: "string" } };

export const config: HostConfig = {
  name: "titles", version: "1.0.0",
  slots: { title: {
    ...contract, contract_version: "1.0.0", source: await source("base/title"),
    grants: [{ effect: "lookup", constraint: null }], budget_ceiling: 2,
  }},
  effects: { lookup: {
    ...contract, required_capability: "read", rollback: "idempotent",
    async handle(key) {
      if (typeof key !== "string") throw new Error("Expected a string");
      return key === "issue" ? "Fix the build" : "Untitled";
    },
  }},
};

export const plugin: Plugin = {
  manifest: {
    ...contract, name: "title/uppercase", version: "1.0.0", extends: "title",
    compatibility: { product: "titles", slots: { title: "^1.0.0" } },
    required_capabilities: [], tests: ["check"],
  },
  modules: { title: await source("plugins/title"), check: await source("plugins/check") },
};
