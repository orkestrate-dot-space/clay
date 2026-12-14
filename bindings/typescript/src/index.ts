import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { existsSync } from "node:fs";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import type { Compatibility, Contract, Grant, Json, Manifest } from "./guest.js";
export type * from "./guest.js";

export type Plugin = { manifest: Manifest; modules: Record<string, string> };
export type Slot = Contract & { contract_version?: string; source: string; grants: Grant[]; budget_ceiling: number };
export type Effect = Contract & {
  required_capability: string;
  rollback: "idempotent" | "compensating" | "non_rollbackable";
  handle: (input: Json) => Json | Promise<Json>;
};
export type HostConfig = {
  name: string;
  version: string;
  slots: Record<string, Slot>;
  effects?: Record<string, Effect>;
  binary?: string;
};
export type Check = { kind: "schema" | "capability" | "budget" | "tests"; outcome: "pass" | "fail"; reason?: string };
export type Snapshot = {
  base_name: string;
  base_version: string;
  base_digest: string;
  active_overlays: { name: string; version: string; package_digest: string; compatibility: Compatibility | null }[];
  slots: Record<string, Contract & { id: string; contract_version: string | null; grants: Grant[]; budget_ceiling: number }>;
};

const moduleSource = ([id, source]: [string, string]) => ({ id, source, language: "js" });

/** One persistent Clay runtime per host. Commands are ordered, effects can overlap. */
export class ClayHost {
  private readonly child: ChildProcessWithoutNullStreams;
  private readonly handlers = new Map<string, Effect["handle"]>();
  private tail: Promise<void> = Promise.resolve();
  private pending?: { resolve: (value: unknown) => void; reject: (error: Error) => void };
  private closed?: Error;

  private constructor(binary: string) {
    this.child = spawn(binary, [], { stdio: "pipe", env: {} });
    this.child.on("error", error => this.close(error));
    this.child.stdin.on("error", error => this.close(error));
    this.child.stderr.pipe(process.stderr, { end: false });
    this.child.on("close", code => this.close(new Error(`Clay host exited (${code})`)));
    createInterface({ input: this.child.stdout }).on("line", line => {
      try {
        const message = JSON.parse(line);
        if (typeof message.effect === "string") {
          void this.effect(message.id, message.effect, message.input);
          return;
        }
        const current = this.pending;
        this.pending = undefined;
        if (!current) throw new Error("Unexpected Clay response");
        if (message.error) current.reject(new Error(message.error));
        else current.resolve(message.result);
      } catch (error) {
        this.close(new Error("Invalid Clay response", { cause: error }));
      }
    });
  }

  static async open(config: HostConfig): Promise<ClayHost> {
    const executable = "clay-node-host" + (process.platform === "win32" ? ".exe" : "");
    const checkout = existsSync(new URL("../bridge/Cargo.toml", import.meta.url));
    const relative = checkout ? "../../../target/debug/" : "./native/target/release/";
    const binary = config.binary ?? fileURLToPath(new URL(relative + executable, import.meta.url));
    if (!config.binary && !existsSync(binary)) {
      throw new Error("Missing Clay host. Build clay-node-host as described in the README or set HostConfig.binary.");
    }
    const host = new ClayHost(binary);
    try {
      const slots = Object.entries(config.slots).map(([id, {source, ...slot}]) =>
        ({ ...slot, id, module: moduleSource([id, source]) }));
      const effects = Object.entries(config.effects ?? {}).map(([name, {handle, ...spec}]) => {
        host.handlers.set(name, handle);
        return { ...spec, name };
      });
      await host.request({ op: "open", name: config.name, version: config.version, slots, effects });
      return host;
    } catch (error) {
      host.close();
      throw error;
    }
  }

  private async effect(reply: number, name: string, input: Json) {
    const handle = this.handlers.get(name);
    try {
      if (!handle) throw new Error("Unknown effect " + name);
      const result = await handle(input);
      if (result === undefined) throw new Error("Effect must return JSON");
      if (!this.closed) this.write({ reply, result });
    } catch (error) {
      if (!this.closed) this.write({ reply, error: String(error) });
    }
  }

  private write(value: unknown) {
    this.child.stdin.write(JSON.stringify(value) + "\n");
  }

  private request<T>(message: object): Promise<T> {
    const task = this.tail.then(() => new Promise<T>((resolve, reject) => {
      if (this.closed) return reject(this.closed);
      this.write(message);
      this.pending = { resolve: value => resolve(value as T), reject };
    }));
    this.tail = task.then(() => {}, () => {});
    return task;
  }

  install({ manifest, modules }: Plugin) {
    return this.request<Check[]>({ op: "install", plugin: {
      manifest, modules: Object.entries(modules).map(moduleSource)
    }});
  }

  remove(name: string) { return this.request<null>({ op: "remove", name }); }
  inspect() { return this.request<Snapshot>({ op: "inspect" }); }
  invoke(slot: string, input: Json) { return this.request<Json>({ op: "invoke", slot, input }); }

  close(error = new Error("Clay host closed")) {
    if (this.closed) return;
    this.closed = error;
    this.pending?.reject(error);
    this.pending = undefined;
    this.child.stdin.end();
    this.child.kill();
  }
}
