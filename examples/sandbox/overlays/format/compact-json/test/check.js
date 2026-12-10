// Declared admission test for format/compact-json (invoked with null
// input and mock effects; must return true / not throw to admit).
import format from "format";

export default function test(input, effects) {
  const out = format(
    { stdout: "  hello   world\n", stderr: "", exit_code: 0, success: true },
    effects
  );
  return (
    out.stdout === "hello world" &&
    out.ok === true &&
    out.exit_code === 0 &&
    out.summary === "ok:hello world"
  );
}
