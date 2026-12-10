// format/requires-exec: deliberately mis-built — it demands the
// `exec` effect on the `format` slot, which is granted nothing.
// Admission rejects it at the capability check and this module never
// runs (see README.md). Kept as the canonical rejected scenario.
export default function main(input, effects) {
  const result = effects.exec({ cmd: "echo", args: [input.stdout] });
  return {
    exit_code: result.exit_code,
    ok: result.success,
    stdout: result.stdout,
    stderr: result.stderr,
    summary: result.stdout,
  };
}
