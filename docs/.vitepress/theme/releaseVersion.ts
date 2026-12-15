/** SemVer without build metadata, which a release tag never carries. */
export const SEMVER =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?$/;

/** Semantic version precedence: negative when `left` is older. */
export function compareVersions(left: string, right: string) {
  const [leftCore, leftPre] = splitVersion(left);
  const [rightCore, rightPre] = splitVersion(right);

  for (let index = 0; index < 3; index++) {
    if (leftCore[index] !== rightCore[index]) return compareDigits(leftCore[index], rightCore[index]);
  }

  if (leftPre.length === 0 || rightPre.length === 0) return rightPre.length - leftPre.length;

  for (let index = 0; index < Math.max(leftPre.length, rightPre.length); index++) {
    const a = leftPre[index];
    const b = rightPre[index];
    if (a === undefined) return -1;
    if (b === undefined) return 1;
    if (a === b) continue;
    const aNumeric = /^\d+$/.test(a);
    const bNumeric = /^\d+$/.test(b);
    if (aNumeric && bNumeric) return compareDigits(a, b);
    if (aNumeric !== bNumeric) return aNumeric ? -1 : 1;
    return a < b ? -1 : 1;
  }

  return 0;
}

function compareDigits(left: string, right: string) {
  return left.length - right.length || (left < right ? -1 : 1);
}

function splitVersion(version: string): [string[], string[]] {
  const [core, pre] = version.split(/-(.*)/s);
  return [core.split("."), pre ? pre.split(".") : []];
}
