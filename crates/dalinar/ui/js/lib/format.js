// Number formatting shared by pages.

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

/** 17095983104 -> "15.9 GB"; small values in MB. */
export function bytes(n) {
  if (n == null) return "–";
  if (n >= GIB) return `${(n / GIB).toFixed(1)} GB`;
  if (n > 0 && n < MIB) return `${Math.max(1, Math.round(n / 1024))} KB`;
  return `${Math.round(n / MIB)} MB`;
}

/** "used / total GB" with one unit, e.g. "1.8 / 15.9 GB". */
export function usedOfTotal(used, total) {
  if (total >= GIB) return `${(used / GIB).toFixed(1)} / ${(total / GIB).toFixed(1)} GB`;
  return `${Math.round(used / MIB)} / ${Math.round(total / MIB)} MB`;
}

export function percent(part, whole) {
  return whole > 0 ? Math.min(100, (100 * part) / whole) : 0;
}
