// Checks a built package: that `@otisk/preview/slim` gives what
// `@otisk/preview` gives, through `withData` and the files in `data/`.
//
//   node --test crates/otisk-wasm/npm/test/slim.test.mjs
//
// OTISK_PREVIEW_PKG names the package directory; the default is
// crates/otisk-wasm/pkg.

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const pkg = resolve(process.env.OTISK_PREVIEW_PKG ?? join(here, "../../pkg"));
const { exports: entries } = JSON.parse(readFileSync(join(pkg, "package.json"), "utf8"));

async function open(entry, wasm) {
  const js = await import(pathToFileURL(join(pkg, entries[entry].default)).href);
  js.initSync({ module: readFileSync(join(pkg, wasm)) });
  return js;
}
const full = await open(".", "otisk_wasm_bg.wasm");
const slim = await open("./slim", "slim/otisk_wasm_bg.wasm");

const file = (name) => new Uint8Array(readFileSync(join(pkg, "data", name)));
const css = "@page { size: A5; margin: 15mm }";
const pdf = (js, html) => js.render_document_pdf(html, css, null, null);
const pixels = (js, html) => js.render_page_rgba(html, css, null, null, null, 0, 1).rgba;

// The tests share one slim instance and run in order: each one needs a file
// no earlier one supplied.

test("without withData a render names the files it needs", () => {
  for (const render of [
    () => pdf(slim, "<p>Text</p>"),
    () => pixels(slim, "<p>Text</p>"),
    () => slim.page_count("<p>Text</p>", css, null, null, null),
    () => slim.layout_report("<p id='a'>Text</p>", css, ["a"], null, null),
    () => new slim.OtiskEngine(null).renderDocumentPdf("<p>Text</p>", css, null),
  ]) {
    assert.throws(render, (error) => {
      assert.ok(error instanceof Error);
      assert.equal(error.name, "MissingDataError");
      assert.deepEqual(error.missing, ["noto-sans-regular.ttf"]);
      assert.match(error.message, /noto-sans-regular\.ttf/);
      return true;
    });
  }
});

test("a loader that fails or returns the wrong thing rejects, and can be tried again", async () => {
  const html = "<p>Text</p>";
  const run = (load) => slim.withData(load, () => pdf(slim, html));
  const offline = new Error("offline");
  await assert.rejects(run(() => Promise.reject(offline)), offline);
  await assert.rejects(run(() => undefined), /returned no bytes for the data file/);
  await assert.rejects(run((name) => file(name).subarray(1)), /it is incomplete/);
  await assert.rejects(
    run(() => new TextEncoder().encode("<!doctype html>")),
    (error) => error instanceof Error && /noto-sans-regular\.ttf/.test(error.message),
  );
  assert.throws(() => pdf(slim, html), { name: "MissingDataError" });
});

test("renders that start together load a file once", async () => {
  const loaded = [];
  const load = async (name) => {
    loaded.push(name);
    await new Promise((done) => setTimeout(done, 5));
    return file(name).buffer; // an ArrayBuffer does as well
  };
  const html = "<h1>Nadpis</h1><p>Příliš žluťoučký kůň</p>";
  const [a, b] = await Promise.all([
    slim.withData(load, () => pdf(slim, html)),
    slim.withData(load, () => pixels(slim, html)),
  ]);
  assert.deepEqual(loaded.sort(), ["noto-sans-bold.ttf", "noto-sans-regular.ttf"]);
  assert.deepEqual(a, pdf(full, html));
  assert.deepEqual(b, pixels(full, html));
});

test("one extra run is enough for a document that needs several files", async () => {
  const html = `<p>שלום مرحبا</p>
    <p lang="cs" style="hyphens: auto; width: 14mm">nejneobhospodařovávatelnější</p>`;
  let runs = 0;
  const loaded = [];
  const result = await slim.withData(
    (name) => (loaded.push(name), file(name)),
    () => ((runs += 1), pdf(slim, html)),
  );
  assert.equal(runs, 2);
  assert.deepEqual(loaded, [
    "noto-sans-hebrew.ttf",
    "noto-sans-arabic.ttf",
    "hyphenation-cs.bincode",
  ]);
  assert.deepEqual(result, pdf(full, html));
  await slim.withData(assert.fail, () => pdf(slim, html));
});

test("an error of the render itself is passed on", async () => {
  await assert.rejects(
    slim.withData(assert.fail, () => {
      throw new RangeError("mine");
    }),
    RangeError,
  );
});

test("the package has every data file, and the engine accepts each", () => {
  const names = slim.dataFileNames();
  assert.deepEqual(readdirSync(join(pkg, "data")).sort(), [...names].sort());
  for (const name of names) slim.supplyData(name, file(name));
  assert.throws(() => slim.supplyData("other.ttf", new Uint8Array()));
  const typings = readFileSync(join(pkg, "slim.d.ts"), "utf8");
  for (const name of names) assert.ok(typings.includes(`"${name}"`), name);
});

test("every file package.json publishes or points at is there", () => {
  const manifest = JSON.parse(readFileSync(join(pkg, "package.json"), "utf8"));
  const targets = Object.values(manifest.exports)
    .flatMap((entry) => (typeof entry === "string" ? [entry] : Object.values(entry)))
    .filter((path) => !path.includes("*"));
  for (const path of [...manifest.files, ...targets]) {
    assert.doesNotThrow(() => readFileSync(join(pkg, path)), path);
  }
});
