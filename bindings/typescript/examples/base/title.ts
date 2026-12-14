import type { Handler } from "@orkestrate/clay/guest";

type Effects = { lookup: (key: string) => Promise<string> };
const title: Handler<string, string, Effects> = (key, effects) => effects.lookup(key);
export default title;
