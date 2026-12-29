// `@otisk/preview/slim`: the same engine without its large data files.
// `withData` gets the ones a document needs from a loader you write.

import { supplyData } from "./slim/otisk_wasm.js";

export * from "./slim/otisk_wasm.js";
export { default } from "./slim/otisk_wasm.js";

/** The loads under way, so renders that start together share them. */
const loading = new Map();

function supply(name, load) {
  let pending = loading.get(name);
  if (!pending) {
    pending = (async () => {
      const bytes = await load(name);
      if (!(bytes instanceof Uint8Array) && !(bytes instanceof ArrayBuffer)) {
        throw new TypeError(`the loader returned no bytes for the data file "${name}"`);
      }
      try {
        supplyData(name, bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes));
      } catch (reason) {
        throw reason instanceof Error ? reason : new Error(String(reason));
      }
    })().finally(() => loading.delete(name));
    loading.set(name, pending);
  }
  return pending;
}

export async function withData(load, render) {
  const asked = new Set();
  for (;;) {
    try {
      return await render();
    } catch (error) {
      if (error?.name !== "MissingDataError") throw error;
      const missing = error.missing.filter((name) => !asked.has(name));
      if (missing.length === 0) throw error;
      for (const name of missing) asked.add(name);
      await Promise.all(missing.map((name) => supply(name, load)));
    }
  }
}
