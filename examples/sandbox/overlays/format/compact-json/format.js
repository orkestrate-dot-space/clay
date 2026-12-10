// format/compact-json: collapse whitespace instead of passing the
// raw streams through. Same schemas as the base slot (admission
// requires an exact match), still zero effects — this module only
// ever receives an empty frozen `effects` object.
export default function main(input, effects) {
  const collapsed = String(input.stdout).trim().replace(/\s+/g, " ");
  const errCollapsed = String(input.stderr).trim().replace(/\s+/g, " ");
  return {
    exit_code: input.exit_code,
    ok: input.success,
    stdout: collapsed,
    stderr: errCollapsed,
    summary:
      (input.success ? "ok" : "fail") +
      ":" +
      collapsed +
      (errCollapsed ? " err=" + errCollapsed : ""),
  };
}
