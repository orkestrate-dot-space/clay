import type { Handler } from "@orkestrate/clay/guest";
import previous from "clay:prev";

const title: Handler<string, string> = async key => (await previous(key)).toUpperCase();
export default title;
