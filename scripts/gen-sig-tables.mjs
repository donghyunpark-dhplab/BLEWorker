#!/usr/bin/env node
/**
 * Regenerates the built-in Bluetooth SIG name tables from the SIG "Assigned Numbers" YAML files.
 *
 *   node scripts/gen-sig-tables.mjs <yaml folder> [--out <dir>] [--date YYYY-MM-DD]
 *   node scripts/gen-sig-tables.mjs --stub [--out <dir>]
 *
 * <yaml folder> is either the `assigned_numbers/` folder of a clone of
 * https://bitbucket.org/bluetooth-SIG/public (the files in its subfolders, as listed in FILES), or a
 * flat folder holding the same eight files:
 *   company_identifiers.yaml, service_uuids.yaml, characteristic_uuids.yaml, descriptors.yaml,
 *   member_uuids.yaml, sdo_uuids.yaml, ad_types.yaml, appearance_values.yaml
 *
 * Writes, into crates/app-egui/src/names (or `--out <dir>`):
 *   company_ids.gen.rs, gatt_names.gen.rs, ad_types.gen.rs — `static` sorted slices that the
 *   hand-written lookups binary-search (the company table is a dense array indexed by id), and
 *   `SIG_TABLES_INCLUDED = true`.
 * `--date` sets the "Generated:" date in the header (default: today, UTC).
 *
 * `--stub` reads no input and writes the same three files with the same items but no entries and
 * `SIG_TABLES_INCLUDED = false`: the public source release ships these stubs, because the SIG data
 * is published under the SIG's own terms. With stubs the app builds and shows numbers instead of
 * names; the tests that check the real table contents skip themselves.
 *
 * Only numbers and names are emitted — the SIG documents' other fields (ids, spec references)
 * and comment headers are dropped. The input is treated as untrusted data: it is parsed by the
 * minimal YAML-subset parser below, which throws on anything outside the simple
 * "key: scalar / key: list of mappings" structure these files use. Nothing from the input is
 * ever evaluated. No npm dependencies.
 */
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

// ───────────────────────────── minimal YAML-subset parser ─────────────────────────────

/** Error with file/line context. */
export class SigYamlError extends Error {
  constructor(message, line, file) {
    super(`${file ?? "<yaml>"}:${line}: ${message}`);
    this.name = "SigYamlError";
  }
}

const KEY_RE = /^([A-Za-z_][A-Za-z0-9_]*):(?:[ ]+(.*))?$/;

/**
 * Parses a scalar. Supports plain scalars, 'single-quoted' ('' escape) and "double-quoted"
 * (\" \\ \/ escapes only). Everything is returned as a string; callers convert.
 */
function parseScalar(raw, err) {
  const s = raw.trim();
  if (s === "") throw err("empty scalar");
  if (s.startsWith("'")) {
    if (s.length < 2 || !s.endsWith("'")) throw err("unterminated single-quoted string");
    const inner = s.slice(1, -1);
    if (/(^|[^'])'([^']|$)/.test(inner.replace(/''/g, ""))) throw err("stray quote in single-quoted string");
    return inner.replace(/''/g, "'");
  }
  if (s.startsWith('"')) {
    if (s.length < 2 || !s.endsWith('"')) throw err("unterminated double-quoted string");
    const inner = s.slice(1, -1);
    let out = "";
    for (let i = 0; i < inner.length; i++) {
      const c = inner[i];
      if (c === "\\") {
        const n = inner[++i];
        if (n === '"' || n === "\\" || n === "/") out += n;
        else throw err(`unsupported escape \\${n ?? ""}`);
      } else if (c === '"') {
        throw err("unescaped quote in double-quoted string");
      } else out += c;
    }
    return out;
  }
  // Plain scalar: refuse anything that could mean YAML syntax we do not implement.
  if (/^[[\]{}&*!|>%@`,?:-]/.test(s) && !/^-?\d/.test(s)) throw err(`unsupported plain scalar start: ${s.slice(0, 20)}`);
  if (/: |\s#/.test(s)) throw err(`ambiguous plain scalar: ${s.slice(0, 40)}`);
  return s;
}

/**
 * Parses the YAML subset used by the SIG assigned-numbers files:
 *   - full-line comments and blank lines
 *   - mappings of `key: scalar` and `key:` followed by a block sequence of mappings
 *   - block sequences whose items are mappings (`- key: value` + continuation keys)
 * Anything else (tabs, flow collections, anchors, multi-line scalars, document markers,
 * duplicate keys, bare sequence scalars, inconsistent indentation) throws SigYamlError.
 * Returns plain objects / arrays / strings.
 */
export function parseSigYaml(text, file) {
  const src = text.replace(/^﻿/, "");
  const lines = [];
  src.split(/\r?\n/).forEach((rawLine, idx) => {
    const lineNo = idx + 1;
    if (/^\s*$/.test(rawLine) || /^\s*#/.test(rawLine)) return;
    if (rawLine.includes("\t")) throw new SigYamlError("tab character", lineNo, file);
    if (/^(---|\.\.\.)(\s|$)/.test(rawLine)) throw new SigYamlError("document markers are not supported", lineNo, file);
    const indent = rawLine.length - rawLine.trimStart().length;
    let body = rawLine.slice(indent).replace(/\s+$/, "");
    let item = false;
    let keyIndent = indent;
    const m = /^-( +)/.exec(body);
    if (m) {
      item = true;
      keyIndent = indent + m[0].length;
      body = body.slice(m[0].length);
    } else if (body === "-") throw new SigYamlError("empty sequence item", lineNo, file);
    const kv = KEY_RE.exec(body);
    if (!kv) throw new SigYamlError(`expected "key: value", got: ${body.slice(0, 40)}`, lineNo, file);
    lines.push({ lineNo, indent, keyIndent, item, key: kv[1], value: kv[2] ?? null });
  });

  let pos = 0;
  const errAt = (l, msg) => new SigYamlError(msg, l?.lineNo ?? "EOF", file);

  /** Consumes one `key: value` / `key:` + sequence line into `obj`. */
  function readPair(obj, l) {
    if (Object.hasOwn(obj, l.key)) throw errAt(l, `duplicate key "${l.key}"`);
    pos++;
    obj[l.key] = l.value === null ? readSequence(l) : parseScalar(l.value, (msg) => errAt(l, msg));
  }

  /** Reads further non-item `key: value` lines at exactly `indent` into `obj`. */
  function readMappingAt(indent, obj) {
    while (pos < lines.length) {
      const l = lines[pos];
      if (!l.item && l.indent === indent) readPair(obj, l);
      else if (l.indent > indent) throw errAt(l, "unexpected indentation");
      else return;
    }
  }

  /** After `key:` with no value: a block sequence of mappings must follow. */
  function readSequence(parent) {
    const first = lines[pos];
    if (!first || !first.item || first.indent < parent.keyIndent) {
      throw errAt(first ?? null, `"${parent.key}:" must be followed by a sequence of mappings`);
    }
    const seqIndent = first.indent;
    const out = [];
    while (pos < lines.length && lines[pos].item && lines[pos].indent === seqIndent) {
      const l = lines[pos];
      const obj = {};
      readPair(obj, l); // the key on the "- " line
      readMappingAt(l.keyIndent, obj); // continuation keys of the same item
      out.push(obj);
    }
    return out;
  }

  const root = {};
  if (lines.length === 0) throw new SigYamlError("no content", 0, file);
  if (lines[0].indent !== 0 || lines[0].item) throw errAt(lines[0], "top level must be a mapping at column 0");
  readMappingAt(0, root);
  if (pos !== lines.length) throw errAt(lines[pos], "trailing content");
  return root;
}

// ───────────────────────────── data extraction ─────────────────────────────

function fail(msg) {
  throw new Error(msg);
}

/** "0x2A37" → 0x2a37, strictly. */
export function parseHex(v, what) {
  if (typeof v !== "string" || !/^0x[0-9A-Fa-f]{1,8}$/.test(v)) fail(`${what}: expected a hex number, got ${JSON.stringify(v)}`);
  return Number.parseInt(v.slice(2), 16);
}

/**
 * Normalizes an assigned name: trims, collapses whitespace, turns the LaTeX subscript markup
 * the SIG uses in a few names into plain text, and rejects anything still looking like markup
 * or control characters.
 */
export function cleanName(v, what) {
  if (typeof v !== "string") fail(`${what}: name is not a string`);
  let s = v.replace(/\\textsubscript\{([^{}\\]*)\}/g, "$1").replace(/\s+/g, " ").trim();
  if (s === "") fail(`${what}: empty name`);
  if (/[\\{}]/.test(s) || /[\u0000-\u001f\u007f]/.test(s)) fail(`${what}: unsupported characters in name ${JSON.stringify(v)}`);
  return s;
}

function list(doc, key, file) {
  const v = doc[key];
  if (!Array.isArray(v)) fail(`${file}: top-level "${key}" list missing`);
  const extra = Object.keys(doc).filter((k) => k !== key);
  if (extra.length) fail(`${file}: unexpected top-level keys ${extra.join(", ")}`);
  return v;
}

/**
 * List of {numberKey, name} → sorted [number, name][], numbers ≤ max. Duplicate numbers are an
 * error unless `joinDuplicates` (ad_types.yaml lists 0x10 twice, once per context), in which
 * case the names are joined with " / " in file order.
 */
function entries(items, numKey, max, file, allowedKeys, joinDuplicates = false) {
  const seen = new Map();
  for (const [i, it] of items.entries()) {
    const what = `${file}[${i}]`;
    for (const k of Object.keys(it)) if (!allowedKeys.includes(k)) fail(`${what}: unexpected key "${k}"`);
    const n = parseHex(it[numKey], `${what}.${numKey}`);
    if (n > max) fail(`${what}: ${numKey} 0x${n.toString(16)} out of range`);
    const name = cleanName(it.name, what);
    if (seen.has(n)) {
      if (!joinDuplicates) fail(`${what}: duplicate ${numKey} 0x${n.toString(16)}`);
      seen.set(n, `${seen.get(n)} / ${name}`);
    } else seen.set(n, name);
  }
  return [...seen.entries()].sort((a, b) => a[0] - b[0]);
}

export function extractTables(docs) {
  const companies = entries(list(docs.company_identifiers, "company_identifiers", "company_identifiers.yaml"), "value", 0xffff, "company_identifiers.yaml", ["value", "name"]);
  const uuidKeys = ["uuid", "name", "id"];
  const services = entries(list(docs.service_uuids, "uuids", "service_uuids.yaml"), "uuid", 0xffff, "service_uuids.yaml", uuidKeys);
  const characteristics = entries(list(docs.characteristic_uuids, "uuids", "characteristic_uuids.yaml"), "uuid", 0xffff, "characteristic_uuids.yaml", uuidKeys);
  const descriptors = entries(list(docs.descriptors, "uuids", "descriptors.yaml"), "uuid", 0xffff, "descriptors.yaml", uuidKeys);
  const members = entries(list(docs.member_uuids, "uuids", "member_uuids.yaml"), "uuid", 0xffff, "member_uuids.yaml", ["uuid", "name"]);
  const sdos = entries(list(docs.sdo_uuids, "uuids", "sdo_uuids.yaml"), "uuid", 0xffff, "sdo_uuids.yaml", ["uuid", "name"]);
  const adTypes = entries(list(docs.ad_types, "ad_types", "ad_types.yaml"), "value", 0xff, "ad_types.yaml", ["value", "name", "reference"], true);

  const appearance = list(docs.appearance_values, "appearance_values", "appearance_values.yaml");
  const categories = [];
  const subcategories = [];
  const seenCat = new Set();
  for (const [i, c] of appearance.entries()) {
    const what = `appearance_values.yaml[${i}]`;
    for (const k of Object.keys(c)) if (!["category", "name", "subcategory"].includes(k)) fail(`${what}: unexpected key "${k}"`);
    const cat = parseHex(c.category, `${what}.category`);
    if (cat > 0x3ff) fail(`${what}: category out of range`);
    if (seenCat.has(cat)) fail(`${what}: duplicate category`);
    seenCat.add(cat);
    categories.push([cat, cleanName(c.name, what)]);
    if (c.subcategory !== undefined) {
      if (!Array.isArray(c.subcategory)) fail(`${what}: subcategory must be a list`);
      for (const [sub, name] of entries(c.subcategory, "value", 0x3f, `${what}.subcategory`, ["value", "name"])) {
        subcategories.push([(cat << 6) | sub, name]);
      }
    }
  }
  categories.sort((a, b) => a[0] - b[0]);
  subcategories.sort((a, b) => a[0] - b[0]);
  return { companies, services, characteristics, descriptors, members, sdos, adTypes, categories, subcategories };
}

// ───────────────────────────── Rust emitters ─────────────────────────────

const hex = (n, w) => "0x" + n.toString(16).toUpperCase().padStart(w, "0");

function header(sources, date) {
  return [
    "// GENERATED FILE — do not edit by hand. Regenerate with:",
    "//   node scripts/gen-sig-tables.mjs <folder with the SIG YAML files>",
    "//",
    "// Data: Bluetooth SIG Assigned Numbers (assigned numbers and names only),",
    "//   https://bitbucket.org/bluetooth-SIG/public/src/main/assigned_numbers/",
    `// Generated: ${date}`,
    "// Source files (sha256, first 16 hex digits):",
    ...sources.map((s) => `//   ${s.path}  ${s.sha}`),
    "",
  ].join("\n");
}

/** Header of the `--stub` files: no SIG data, and how to generate the real tables. */
function stubHeader() {
  return [
    "// GENERATED STUB — do not edit by hand. Written by:",
    "//   node scripts/gen-sig-tables.mjs --stub",
    "//",
    "// The Bluetooth SIG Assigned Numbers data is NOT included in this source release: the SIG",
    "// publishes it under its own terms. These tables are empty, so the app shows company",
    "// identifiers, UUIDs, AD types and appearance values as numbers (e.g. company 0x0059).",
    "//",
    "// To build with the names, generate the real tables from the SIG's YAML files",
    "// (https://bitbucket.org/bluetooth-SIG/public, folder `assigned_numbers/`). From the",
    "// repository root:",
    "//   git clone --depth 1 https://bitbucket.org/bluetooth-SIG/public.git <sig-folder>",
    "//   node scripts/gen-sig-tables.mjs <sig-folder>/assigned_numbers",
    "// This overwrites company_ids.gen.rs, gatt_names.gen.rs and ad_types.gen.rs in",
    "// crates/app-egui/src/names.",
    "",
  ].join("\n");
}

/** Last item of every generated file: whether the tables hold the SIG data. */
function includedConst(included) {
  return (
    "\n/// `false` when this file is a stub without the Bluetooth SIG data (`gen-sig-tables.mjs --stub`).\n" +
    `pub const SIG_TABLES_INCLUDED: bool = ${included};\n`
  );
}

/** Rust string literal. Names were already vetted by cleanName (no control chars, `\\`, braces). */
function rs(s) {
  return `"${s.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
}

/** Slice literal; an empty one (stub) is `&[]`. */
function slice(lines) {
  return lines.length ? `&[\n${lines.join("\n")}\n]` : "&[]";
}

function rustTable(name, ty, rows, width, doc) {
  const body = rows.map(([n, s]) => `    (${hex(n, width)}, ${rs(s)}),`);
  return `/// ${doc}\npub static ${name}: &[(${ty}, &str)] = ${slice(body)};\n`;
}

/** `head`: the header (`header(...)` or `stubHeader()`); `included`: SIG_TABLES_INCLUDED. */
export function emitCompaniesRs(t, head, included) {
  const max = t.companies.length ? t.companies[t.companies.length - 1][0] : -1;
  const byId = new Map(t.companies);
  const rows = [];
  for (let i = 0; i <= max; i++) rows.push(`    /* ${hex(i, 4)} */ ${rs(byId.get(i) ?? "")},`);
  return (
    head +
    "\n/// Company Identifier → registered name, indexed by the identifier. \"\" = not assigned.\n" +
    `pub static COMPANY_NAMES: &[&str] = ${slice(rows)};\n\n` +
    `/// Number of assigned identifiers in \`COMPANY_NAMES\`.\npub const COMPANY_ENTRY_COUNT: usize = ${t.companies.length};\n` +
    includedConst(included)
  );
}

export function emitGattRs(t, head, included) {
  return (
    [
      head,
      rustTable("SIG_SERVICES", "u16", t.services, 4, "GATT services (service_uuids.yaml), 16-bit UUID → name."),
      rustTable("SIG_CHARACTERISTICS", "u16", t.characteristics, 4, "GATT characteristics (characteristic_uuids.yaml), 16-bit UUID → name."),
      rustTable("SIG_DESCRIPTORS", "u16", t.descriptors, 4, "GATT descriptors (descriptors.yaml), 16-bit UUID → name."),
      rustTable("SIG_MEMBER_UUIDS", "u16", t.members, 4, "16-bit UUIDs assigned to SIG member companies (member_uuids.yaml), UUID → company."),
      rustTable("SIG_SDO_UUIDS", "u16", t.sdos, 4, "16-bit UUIDs assigned to standards organizations (sdo_uuids.yaml), UUID → name."),
    ].join("\n") + includedConst(included)
  );
}

export function emitAdTypesRs(t, head, included) {
  return (
    [
      head,
      rustTable("SIG_AD_TYPES", "u8", t.adTypes, 2, "AD types (ad_types.yaml), type byte → name."),
      rustTable("SIG_APPEARANCE_CATEGORIES", "u16", t.categories, 3, "Appearance categories (appearance_values.yaml), category (bits 15..6) → name."),
      rustTable("SIG_APPEARANCE_SUBCATEGORIES", "u16", t.subcategories, 4, "Appearance sub-categories (appearance_values.yaml), full 16-bit appearance value → name."),
    ].join("\n") + includedConst(included)
  );
}

/** Tables with no entries, for `--stub`. */
export const EMPTY_TABLES = Object.freeze({
  companies: [],
  services: [],
  characteristics: [],
  descriptors: [],
  members: [],
  sdos: [],
  adTypes: [],
  categories: [],
  subcategories: [],
});

// ───────────────────────────── main ─────────────────────────────

const FILES = {
  company_identifiers: "company_identifiers/company_identifiers.yaml",
  service_uuids: "uuids/service_uuids.yaml",
  characteristic_uuids: "uuids/characteristic_uuids.yaml",
  descriptors: "uuids/descriptors.yaml",
  member_uuids: "uuids/member_uuids.yaml",
  sdo_uuids: "uuids/sdo_uuids.yaml",
  ad_types: "core/ad_types.yaml",
  appearance_values: "core/appearance_values.yaml",
};

const USAGE =
  "usage: node scripts/gen-sig-tables.mjs <yaml folder> [--out <dir>] [--date YYYY-MM-DD]\n" +
  "       node scripts/gen-sig-tables.mjs --stub [--out <dir>]";

function main(argv) {
  const args = argv.slice(2);
  let inDir = null;
  let stub = false;
  let outDir = resolve(dirname(fileURLToPath(import.meta.url)), "../crates/app-egui/src/names");
  let date = new Date().toISOString().slice(0, 10);
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--out") outDir = resolve(args[++i] ?? fail("--out needs a value"));
    else if (args[i] === "--date") date = args[++i] ?? fail("--date needs a value");
    else if (args[i] === "--stub") stub = true;
    else if (args[i].startsWith("--")) fail(`unknown option ${args[i]}\n${USAGE}`);
    else if (inDir === null) inDir = resolve(args[i]);
    else fail(`unexpected argument ${args[i]}`);
  }
  if (stub && inDir) fail(`--stub takes no YAML folder\n${USAGE}`);
  if (!stub && !inDir) fail(USAGE);
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date)) fail("--date must be YYYY-MM-DD");

  let outputs;
  let counts;
  if (stub) {
    const head = stubHeader();
    outputs = [
      ["company_ids.gen.rs", emitCompaniesRs(EMPTY_TABLES, head, false)],
      ["gatt_names.gen.rs", emitGattRs(EMPTY_TABLES, head, false)],
      ["ad_types.gen.rs", emitAdTypesRs(EMPTY_TABLES, head, false)],
    ];
    counts = "stub: no SIG data";
  } else {
    const docs = {};
    const sources = {};
    for (const [key, rel] of Object.entries(FILES)) {
      const file = `${key}.yaml`;
      // `assigned_numbers/` of the SIG repository, or a flat folder with the eight files.
      const nested = join(inDir, rel);
      const buf = readFileSync(existsSync(nested) ? nested : join(inDir, file));
      sources[key] = { path: `assigned_numbers/${rel}`, sha: createHash("sha256").update(buf).digest("hex").slice(0, 16) };
      docs[key] = parseSigYaml(buf.toString("utf8"), file);
    }
    const t = extractTables(docs);
    const head = (...keys) => header(keys.map((k) => sources[k]), date);
    outputs = [
      ["company_ids.gen.rs", emitCompaniesRs(t, head("company_identifiers"), true)],
      ["gatt_names.gen.rs", emitGattRs(t, head("service_uuids", "characteristic_uuids", "descriptors", "member_uuids", "sdo_uuids"), true)],
      ["ad_types.gen.rs", emitAdTypesRs(t, head("ad_types", "appearance_values"), true)],
    ];
    counts = JSON.stringify(Object.fromEntries(Object.entries(t).map(([k, v]) => [k, v.length])));
  }
  for (const [name, content] of outputs) writeFileSync(resolve(outDir, name), content, "utf8");
  console.log(`wrote ${outputs.map((o) => resolve(outDir, o[0])).join("\n      ")}`);
  console.log(counts);
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    main(process.argv);
  } catch (e) {
    console.error(`gen-sig-tables: ${e instanceof Error ? e.message : String(e)}`);
    process.exit(1);
  }
}
