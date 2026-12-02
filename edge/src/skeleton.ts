/**
 * Name skeleton: digits and doubled letters read as letters (`zer0n`,
 * `g00gle`, `rn` as `m`), with `-` and `_` gone: what a name looks like at
 * a glance. Used to spot a name impersonating another.
 */
export const skeleton = (name: string): string =>
  name
    .toLowerCase()
    .replace(/[-_.\s]/g, "")
    .replace(/0/g, "o")
    .replace(/[1|!]/g, "l")
    .replace(/3/g, "e")
    .replace(/4/g, "a")
    .replace(/5/g, "s")
    .replace(/7/g, "t")
    .replace(/8/g, "b")
    .replace(/9/g, "g")
    .replace(/vv/g, "w")
    .replace(/rn/g, "m");
