export * from "./slim/otisk_wasm.js";
export { default } from "./slim/otisk_wasm.js";

/** The name of one of the files in the package's `data` folder. */
export type DataFileName =
  | "noto-sans-regular.ttf"
  | "noto-sans-bold.ttf"
  | "noto-sans-hebrew.ttf"
  | "noto-sans-arabic.ttf"
  | "noto-sans-variable.ttf"
  | "hyphenation-cs.bincode"
  | "hyphenation-de.bincode"
  | "hyphenation-en-gb.bincode"
  | "hyphenation-en-us.bincode"
  | "hyphenation-fr.bincode"
  | "fogra39.icc";

/** What every render of the slim build throws when it needs a file it was not given. */
export interface MissingDataError extends Error {
  readonly name: "MissingDataError";
  /** The files to pass to `supplyData` before trying again. */
  readonly missing: DataFileName[];
}

/** Returns the unchanged bytes of the package's `data/<name>`. */
export type DataLoader = (
  name: DataFileName,
) => Uint8Array | ArrayBuffer | Promise<Uint8Array | ArrayBuffer>;

/**
 * Run `render`, and when it needs data files the engine was not given, get
 * them from `load`, hand them over and run it again.
 *
 * A file is loaded at most once and kept until the page or worker ends, so
 * only a document that needs something new runs twice. `render` can be any
 * code that calls the engine; it has to be fine with running again from the
 * start.
 *
 * Calls that need the same file at the same time share one load, by whichever
 * `load` was asked first, and its failure as well.
 *
 * Rejects with what `load` or `render` threw, or with an `Error` when `load`
 * returned something other than the file.
 */
export function withData<T>(load: DataLoader, render: () => T | Promise<T>): Promise<T>;
