// Import with "import type". Guest modules must have no runtime SDK dependency.
export type Json = string | boolean | number | null | Json[] | { [key: string]: Json };
export type Schema = boolean | { [key: string]: Json };
export type Grant = { effect: string; constraint: Json };
export type Contract = { input_schema: Schema; output_schema: Schema };
export type Handler<Input, Output, Effects = Record<never, never>> =
  (input: Input, effects: Readonly<Effects>) => Output | Promise<Output>;
export type Previous<Input, Output> = (input: Input) => Promise<Output>;
export type Compatibility = { product: string; slots: Record<string, string> };
export type Manifest = Contract & {
  compatibility?: Compatibility;
  name: string;
  version: string;
  required_capabilities: Grant[];
  tests: string[];
  budget?: number;
} & ({ replaces: string; extends?: never } | { extends: string; replaces?: never });
