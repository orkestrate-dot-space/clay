import type { Handler } from "@orkestrate/clay/guest";
const check: Handler<null, boolean> = (_, effects) => Object.keys(effects).length === 0;
export default check;
