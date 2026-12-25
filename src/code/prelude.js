// Embedded fluent DSL prelude for the `code` tool.
//
// Evaluated as an initializer function `(__host, __callNowMs) => void` so
// `__host` stays strictly private inside this closure and never leaks onto
// `globalThis`. `Math.random`, `Date.now`/`new Date()`, and `performance.now`
// are made deterministic per pass so speculative replay always converges.
(function (__host, __callNowMs) {
"use strict";

// Capture clean intrinsic helpers before user code runs so prototype or global
// mutation cannot corrupt prelude serialization or host calls.
const __jsonStringify = JSON.stringify;
const __objectCreate = Object.create;
const __getOwnPropDescs = Object.getOwnPropertyDescriptors;
const __getPrototypeOf = Object.getPrototypeOf;
const __hasOwn = Object.prototype.hasOwnProperty;
const __arrayPush = Array.prototype.push;
const __defineProperty = Object.defineProperty;
const __freeze = Object.freeze;

// Remove dynamic eval from the global scope; user code is evaluated by the host.
delete globalThis.eval;

// Deterministic PRNG (Mulberry32) reset at the start of every replay pass.
let __rngState = 0x9e3779b9 >>> 0;
Math.random = function random() {
  __rngState = (__rngState + 0x6d2b79f5) >>> 0;
  let t = Math.imul(__rngState ^ (__rngState >>> 15), 1 | __rngState);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};

// Pin wall-clock reads to the single timestamp captured when the call began.
const __OrigDate = Date;
function __PinnedDate(...args) {
  if (!new.target) return new __OrigDate(__callNowMs).toString();
  return args.length === 0 ? new __OrigDate(__callNowMs) : new __OrigDate(...args);
}
__PinnedDate.prototype = __OrigDate.prototype;
__PinnedDate.now = () => __callNowMs;
__PinnedDate.parse = __OrigDate.parse;
__PinnedDate.UTC = __OrigDate.UTC;
globalThis.Date = __PinnedDate;

const ALIAS = {
  usages: "refs", references: "refs", uses: "refs", refsTo: "refs",
  whoCalls: "callers", calledBy: "callers", calls: "callees",
  implementations: "impls", implementors: "impls", implementers: "impls",
  children: "members", methods: "members", symbols: "members", outline: "members", fields: "members",
  source: "body", code: "body", show: "body", full: "body",
  signatures: "sigs", signature: "sigs", sig: "sigs",
  line_: "lines", list: "lines", context: "around",
  within: "in", inside: "in", under: "in",
  exclude: "not", without: "not",
  except: "minus", difference: "minus", subtract: "minus",
  intersect: "and", intersection: "and",
  union: "or", plus: "or", concat: "or",
  limit: "first", take: "first", head: "first", top: "first",
  enclosing: "parent", container: "parent",
  path_to: "pathTo", callPath: "pathTo",
  importedBy: "importers",
  where: "filter", ofKind: "kind", kinds: "kind",
  supers: "supertypes", bases: "supertypes", parents: "supertypes",
  subs: "subtypes", derived: "subtypes",
  typeHierarchy: "hierarchy",
  graph: "callGraph",
  links: "externalLinks",
};

class Places extends Array {
  constructor(...args) {
    super(...args);
    this.how = "";
    this.level = "auto";
    this.pad = 3;
    this.exact = true;
    this.part = false;
    this.misses = [];
    this.unresolved = 0;
    this._scan = null;
  }
  static get [Symbol.species]() {
    return Array;
  }
}

const isRegex = (x) => x instanceof RegExp || Object.prototype.toString.call(x) === "[object RegExp]";
const basename = (p) => { const i = p.lastIndexOf("/"); return i >= 0 ? p.slice(i + 1) : p; };
const callable = (s) => s && (s.kind === "fn" || s.kind === "method");
const isTypeKind = (k) => /^(struct|enum|trait|class|interface|union|type)$/.test(k || "");
const isDocOrAttr = (line) =>
  line.startsWith("//") ||
  line.startsWith("/*") ||
  line.startsWith("*") ||
  (line.startsWith("[") && line.endsWith("]")) ||
  line.startsWith("@") ||
  line.startsWith("#");

const isTestPathCache = new Map();
const isTestPath = (file) => memo(isTestPathCache, file, (f) => __host.isTestPath(f));

function normPath(raw) {
  const s = String(raw || "")
    .trim()
    .replace(/\\/g, "/")
    .replace(/^(?:\.\/)+/, "")
    .replace(/^\/+/, "")
    .replace(/\/+$/, "");
  return s === "." ? "" : s;
}

const toList = (v) => (Array.isArray(v) ? v.map(String) : v ? [String(v)] : []);

function parseNonNegInt(value, fallback) {
  if (value === undefined || value === null || value === "") return fallback;
  const n = Number(value);
  return Number.isFinite(n) ? Math.max(0, Math.floor(n)) : fallback;
}

const PLACE_PROPS = /^(name|owner|kind|path|line|end|sig|text|isTest|note)$/;
let cachedExtensions = null;
function knownExtensions() {
  if (cachedExtensions === null) {
    cachedExtensions = new Set();
    for (const f of allFiles()) {
      const base = basename(f);
      const dot = base.lastIndexOf(".");
      if (dot > 0 && dot < base.length - 1) {
        cachedExtensions.add(base.slice(dot + 1).toLowerCase());
      }
    }
  }
  return cachedExtensions;
}

const textCache = new Map();
function fileLines(file) {
  let lines = textCache.get(file);
  if (lines === undefined) {
    lines = __host.text(file);
    textCache.set(file, lines);
  }
  return lines;
}

let cachedFiles = null;
function allFiles() {
  if (cachedFiles === null) cachedFiles = __host.files();
  return cachedFiles;
}

const byNameCache = new Map();
const byFileCache = new Map();
const symByIdCache = new Map();
const refsToCache = new Map();
const refsToNsCache = new Map();
const callersCache = new Map();
const refsFromCache = new Map();
const implsCache = new Map();
const typeMembersCache = new Map();
const byMeaningCache = new Map();
const callPathCache = new Map();
const fileImportsCache = new Map();
const searchCache = new Map();
const symbolSearchCache = new Map();
const symbolAtCache = new Map();
const typeHierarchyCache = new Map();
const callGraphCache = new Map();
const flowReachesCache = new Map();
const flowIntoCache = new Map();
const flowBetweenCache = new Map();
const externalLinksCache = new Map();
const symbolEdgesCache = new Map();
const unusedCache = new Map();
const serverFilesCache = new Map();
const serverReadCache = new Map();
const serverGrepCache = new Map();
const planCache = new Map();
let cachedCycles = null;
let cachedDuplicates = null;
let cachedProjects = null;
let cachedDomains = null;
let cachedCodebases = null;
let cachedStatus = null;
let cachedFileTree = null;

function memo(cache, key, load) {
  let val = cache.get(key);
  if (val === undefined) {
    val = load(key);
    cache.set(key, val);
  }
  return val;
}

function indexSyms(list) {
  if (!Array.isArray(list)) return;
  for (const s of list) {
    if (s && s.id) symByIdCache.set(s.id, s);
  }
}

function getByName(name) {
  return memo(byNameCache, name, (k) => {
    const res = __host.byName(k);
    indexSyms(res.syms);
    indexSyms(res.similar);
    return res;
  });
}
function getByFile(file) {
  return memo(byFileCache, file, (k) => {
    const syms = __host.byFile(k);
    indexSyms(syms);
    return syms;
  });
}
function getSymById(id) { return memo(symByIdCache, id, (k) => __host.symById(k)); }
function getRefsTo(id) { return memo(refsToCache, id, (k) => __host.refsTo(k)); }
function getRefsToNs(id, ns) {
  return memo(refsToNsCache, `${id}\0${ns}`, () => __host.refsToNs(id, ns));
}
function getCallers(id) {
  return memo(callersCache, id, (k) => {
    const res = __host.callers(k);
    if (res && res.callers) {
      for (const hit of res.callers) {
        if (hit.caller) symByIdCache.set(hit.caller.id, hit.caller);
      }
    }
    return res;
  });
}
function getRefsFrom(id) { return memo(refsFromCache, id, (k) => __host.refsFrom(k)); }
function getImplementors(id) {
  return memo(implsCache, id, (k) => {
    const syms = __host.implementors(k);
    indexSyms(syms);
    return syms;
  });
}
function getTypeMembers(id) {
  return memo(typeMembersCache, id, (k) => {
    const syms = __host.typeMembers(k);
    indexSyms(syms);
    return syms;
  });
}
function getByMeaning(phrase) { return memo(byMeaningCache, phrase, (k) => __host.byMeaning(k)); }
function getCallPath(fromId, toId) {
  return memo(callPathCache, `${fromId}\0${toId}`, () => {
    const syms = __host.callPath(fromId, toId);
    indexSyms(syms);
    return syms;
  });
}
function getFileImports(path) {
  return memo(fileImportsCache, path || "", (k) => __host.fileImports(k));
}
function getSearch(spec) {
  const raw = __jsonStringify(spec);
  return memo(searchCache, raw, (k) => __host.search(k));
}
function getSymbolSearch(spec) {
  const raw = __jsonStringify(spec);
  return memo(symbolSearchCache, raw, (k) => {
    const syms = __host.symbolSearch(k);
    indexSyms(syms);
    return syms;
  });
}
function getSymbolAt(path, line, col) {
  const key = `${path}\0${line}\0${col || 0}`;
  return memo(symbolAtCache, key, () => {
    const sym = col ? __host.symbolAt(path, line, col) : __host.symbolAt(path, line);
    if (sym) symByIdCache.set(sym.id, sym);
    return sym;
  });
}
function getTypeHierarchy(symbol, direction, depth) {
  const key = `${symbol}\0${direction}\0${depth}`;
  return memo(typeHierarchyCache, key, () => __host.typeHierarchy(symbol, direction, depth));
}
function getCallGraph(symbol, direction, depth) {
  const key = `${symbol}\0${direction}\0${depth}`;
  return memo(callGraphCache, key, () => {
    const graph = __host.callGraph(symbol, direction, depth);
    indexSyms(graph.nodes);
    return graph;
  });
}
function getFlowReaches(from) { return memo(flowReachesCache, from, (k) => __host.flowReaches(k)); }
function getFlowInto(to) { return memo(flowIntoCache, to, (k) => __host.flowInto(k)); }
function getFlowBetween(from, to) {
  return memo(flowBetweenCache, `${from}\0${to}`, () => {
    const syms = __host.flowBetween(from, to);
    indexSyms(syms);
    return syms;
  });
}
function getExternalLinks(path) {
  const key = path || "";
  return memo(externalLinksCache, key, () => (path ? __host.externalLinks(path) : __host.externalLinks()));
}
function getSymbolEdges(path) {
  const key = path || "";
  return memo(symbolEdgesCache, key, () => (path ? __host.symbolEdges(path) : __host.symbolEdges()));
}

function symAt(file, line) {
  const list = getByFile(file);
  let best = null;
  for (const s of list) {
    if (s.line <= line && s.end >= line) {
      if (!best || (s.end - s.line) < (best.end - best.line)) best = s;
    }
  }
  return best;
}

function outerSym(s) {
  let cur = s;
  let guard = 0;
  while (cur && (cur.kind === "field" || cur.kind === "term") && cur.parent_id && guard++ < 16) {
    const p = getSymById(cur.parent_id);
    if (!p) break;
    cur = p;
  }
  return cur;
}

function fallbackSig(lines, line, end, fallbackName) {
  const idx = Math.max(0, line - 1);
  const rawFirst = lines[idx] ? lines[idx].trim() : "";
  if (rawFirst === "{" && idx > 0) {
    const above = lines[idx - 1].trim();
    if (above && !isDocOrAttr(above)) return above;
  }
  const stop = Math.min(lines.length, Math.max(line, Math.min(end, line + 6)));
  for (let i = idx; i < stop; i++) {
    const trimmed = lines[i].trim();
    if (trimmed && !isDocOrAttr(trimmed)) return trimmed;
  }
  return rawFirst || fallbackName;
}

function makePlaceFromSym(s, sites = []) {
  const lines = fileLines(s.path);
  const sig = s.sig || fallbackSig(lines, s.line, s.end, s.name);
  return {
    name: s.name,
    owner: s.owner,
    kind: s.kind,
    path: s.path,
    line: s.line,
    end: s.end,
    sig,
    isTest: Boolean(s.is_test),
    sym: s,
    sites,
    note: undefined,
    get text() {
      return fileLines(s.path).slice(s.line - 1, s.end).join("\n");
    },
  };
}

function isTestAt(file, line) {
  const cached = byFileCache.get(file);
  if (cached) {
    let best = null;
    for (const s of cached) {
      if (s.line <= line && s.end >= line) {
        if (!best || (s.end - s.line) < (best.end - best.line)) best = s;
      }
    }
    if (best) return Boolean(best.is_test);
  }
  return isTestPath(file);
}

class LinePlace {
  constructor(file, a, b, knownSig) {
    this.name = `${file}:${a}`;
    this._owner = undefined;
    this.kind = a === b ? "line" : "lines";
    this.path = file;
    this.line = a;
    this.end = b;
    this.sig = knownSig !== undefined ? knownSig : (fileLines(file)[a - 1] ? fileLines(file)[a - 1].trim() : "");
    this.isTest = knownSig !== undefined ? isTestPath(file) : isTestAt(file, a);
    this.sym = undefined;
    this.sites = [];
    this.note = undefined;
  }
  get owner() {
    if (this._owner === undefined) {
      const enclosing = symAt(this.path, this.line);
      this._owner = enclosing ? enclosing.qual : "";
    }
    return this._owner;
  }
  set owner(v) {
    this._owner = v;
  }
  get text() {
    return fileLines(this.path).slice(this.line - 1, this.end).join("\n");
  }
}

function linePlace(file, a, b = a, knownSig = undefined) {
  return new LinePlace(file, a, b, knownSig);
}

function filePlace(file) {
  const lines = fileLines(file);
  return {
    name: basename(file),
    owner: "",
    kind: "file",
    path: file,
    line: 1,
    end: lines.length,
    sig: file,
    isTest: isTestAt(file, 1),
    sym: undefined,
    sites: [],
    note: undefined,
    get text() {
      return fileLines(file).join("\n");
    },
  };
}

const placeKey = (p) => (p.sym ? p.sym.id : `${p.path}:${p.line}-${p.end}`);

function clonePlace(p) {
  const own = __objectCreate(__getPrototypeOf(p), __getOwnPropDescs(p));
  own.sites = p.sites ? [...p.sites] : [];
  return own;
}

function wrapPlace(p) {
  return new Proxy(p, {
    get(target, prop) {
      if (typeof prop === "symbol" || prop in target) return Reflect.get(target, prop);
      const name = __hasOwn.call(METHODS, prop)
        ? prop
        : __hasOwn.call(ALIAS, prop)
          ? ALIAS[prop]
          : undefined;
      if (name) {
        const one = new Places();
        one.how = target.name;
        __arrayPush.call(one, target);
        return (...args) => METHODS[name].apply(wrap(one), args);
      }
      if (prop === "toJSON") {
        return () => ({
          name: target.owner ? `${target.owner}::${target.name}` : target.name,
          kind: target.kind,
          at: `${target.path}:${target.line}`,
        });
      }
      return undefined;
    },
  });
}

function makeSet(items, how, from) {
  const out = new Places();
  const by = new Map();
  for (const p of items) {
    const k = placeKey(p);
    const had = by.get(k);
    if (had) {
      for (const s of (p.sites || [])) {
        if (!had.sites.some((x) => x.path === s.path && x.line === s.line)) had.sites.push(s);
      }
    } else {
      by.set(k, clonePlace(p));
    }
  }
  for (const p of by.values()) out.push(wrapPlace(p));
  out.how = how;
  out.exact = from ? from.exact : true;
  out.part = from ? from.part : false;
  out.misses = from ? [...from.misses] : [];
  out.unresolved = from ? from.unresolved : 0;
  return wrap(out);
}

function makeScanSet(scan, how, from) {
  const out = new Places();
  out._scan = scan;
  out.how = how;
  out.exact = from ? from.exact : true;
  out.part = from ? from.part : false;
  out.misses = from ? [...from.misses] : [];
  out.unresolved = from ? from.unresolved : 0;
  return wrap(out);
}

function scanHitPlace(h, wrapped = false) {
  const p = linePlace(h.path, h.line, h.line, h.text);
  p.sites.push({ path: h.path, line: h.line });
  return wrapped ? wrapPlace(p) : p;
}

function materialize(target) {
  if (!target._scan) return target;
  const scan = target._scan;
  target._scan = null;
  const hits = __host.scanItems(scan.id);
  for (let i = 0; i < hits.length; i++) {
    __arrayPush.call(target, scanHitPlace(hits[i], true));
  }
  return target;
}

function encodeScanFilters(args) {
  const flat = args.flat();
  const specs = [];
  for (const a of flat) {
    if (typeof a === "string") {
      specs.push({ kind: "string", value: a });
    } else if (isRegex(a)) {
      specs.push({ kind: "regex", pattern: a.source, flags: a.flags.replace(/[gy]/g, "") });
    } else {
      return null;
    }
  }
  return specs;
}

function makeGlobPred(pat) {
  const clean = normPath(pat);
  if (/^tests?$/.test(clean)) return (p) => p.isTest;
  if (/[*?{]/.test(clean)) return (p) => __host.glob(clean, p.path);
  if (!clean) return () => false;
  return (p) =>
    p.path === clean ||
    p.path.startsWith(clean + "/") ||
    p.path.includes("/" + clean + "/") ||
    p.path.endsWith("/" + clean);
}

function matcher(args) {
  const flat = args.flat();
  const tests = flat.map((a) => {
    if (typeof a === "string") return makeGlobPred(a);
    if (isRegex(a)) return (p) => a.test(p.path);
    if (typeof a === "function") return (p) => Boolean(a(p));
    const keys = new Set([...toPlaces(a)].map(placeKey));
    return (p) => keys.has(placeKey(p));
  });
  return (p) => tests.some((t) => t(p));
}

function toPlaces(x) {
  if (x instanceof Places) return x;
  if (typeof x === "string" || isRegex(x)) return find(x);
  if (Array.isArray(x)) return makeSet(x, "");
  if (x && typeof x === "object" && "path" in x) return makeSet([x], "");
  return makeSet([], "");
}

function symsOf(p) {
  if (p.sym) return [p.sym];
  if (p.kind === "file") return getByFile(p.path).filter((s) => !s.parent_id);
  const s = symAt(p.path, p.line);
  return s ? [s] : [];
}

function declaredTraitMethods(s) {
  const out = [];
  for (const id of (s.impl_ids || [])) {
    const t = getSymById(id);
    if (t && callable(t)) out.push(t);
  }
  return out;
}

function insideSyms(s, depth = 0) {
  if (depth > 8) return [s];
  const out = [s];
  for (const cid of (s.children_ids || [])) {
    const c = getSymById(cid);
    if (c && !callable(c) && c.kind !== "mod") {
      for (const nested of insideSyms(c, depth + 1)) out.push(nested);
    }
  }
  return out;
}

function callersOf(s, unresolvedAcc) {
  if (s.kind === "section" || s.kind === "doc") return [];
  const steps = [];
  const targets = [s, ...declaredTraitMethods(s)];
  for (const d of targets) {
    const direct = getCallers(d.id);
    if (direct === null) continue;
    if (direct.supported) {
      if (unresolvedAcc) unresolvedAcc.count += (direct.unresolved || 0);
      for (const hit of (direct.callers || [])) {
        if (hit.caller && hit.caller.id !== s.id && hit.caller.kind !== "mod") {
          steps.push({
            to: hit.caller,
            site: { path: hit.path, line: hit.line },
            note: d.id === s.id ? undefined : `through the trait: ${d.qual}`,
          });
        }
      }
      continue;
    }
    const inc = getRefsTo(d.id);
    if (unresolvedAcc) unresolvedAcc.count += (inc.unresolved || 0);
    for (const r of inc.refs) {
      if (r.is_import) continue;
      const from = r.from_id ? getSymById(r.from_id) : symAt(r.path, r.line);
      const to = outerSym(from);
      if (to && to.id !== s.id && to.kind !== "mod") {
        steps.push({
          to,
          site: { path: r.path, line: r.line },
          note: d.id === s.id ? undefined : `through the trait: ${d.qual}`,
        });
      }
    }
  }
  return steps;
}

function calleesOf(s) {
  const steps = [];
  for (const inner of insideSyms(s)) {
    for (const r of getRefsFrom(inner.id)) {
      const to = getSymById(r.sym_id);
      if (!to || to.id === s.id || !callable(to)) continue;
      const site = { path: r.path, line: r.line };
      steps.push({ to, site, note: undefined });
      const parent = to.parent_id ? symByIdCache.get(to.parent_id) : null;
      const mayDispatch =
        to.kind === "trait" ||
        to.kind === "interface" ||
        (parent && (parent.kind === "trait" || parent.kind === "interface")) ||
        Boolean(to.owner && /^I[A-Z]/.test(to.owner));
      if (mayDispatch) {
        for (const imp of getImplementors(to.id)) {
          if (imp.id !== s.id) {
            steps.push({ to: imp, site, note: `through the trait: ${to.qual}` });
          }
        }
      }
    }
  }
  return steps;
}

function implsOf(s) {
  const directSyms = getImplementors(s.id);
  const inc = getRefsTo(s.id);
  const directByName = new Map();
  for (const to of directSyms) {
    if (!directByName.has(to.name)) directByName.set(to.name, []);
    directByName.get(to.name).push(to);
  }
  const blocks = [];
  const blockById = new Map();
  const escaped = s.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const traitForRe = new RegExp(`\\b${escaped}\\b.*\\bfor\\b`);
  for (const r of inc.refs) {
    const snippet = fileLines(r.path).slice(r.line - 1, r.line + 2).join(" ");
    const m = /^\s*(?:unsafe )?impl\b.*?\bfor\s+(?:&?(?:mut )?|Box<dyn )?([\w:]+)/.exec(snippet);
    if (!m || !traitForRe.test(snippet)) continue;
    const typeName = m[1].split("::").at(-1);
    const localMatch = directByName.get(typeName);
    let candidates = localMatch ? localMatch.filter((x) => isTypeKind(x.kind)) : [];
    if (candidates.length === 0 && directSyms.length === 0) {
      candidates = getByName(typeName).syms.filter((x) => isTypeKind(x.kind));
    }
    candidates = [...candidates].sort((a, b) => Number(b.path === r.path) - Number(a.path === r.path));
    if (candidates[0]) {
      const entry = { to: candidates[0], site: { path: r.path, line: r.line }, note: undefined };
      blocks.push(entry);
      if (!blockById.has(candidates[0].id)) blockById.set(candidates[0].id, entry);
    }
  }
  const direct = directSyms.map((to) => {
    const matched = blockById.get(to.id);
    return {
      to,
      site: matched ? matched.site : null,
      note: undefined,
    };
  });
  return [...direct, ...blocks];
}

function stepGraph(set, how, depth, nextFn, trackUnresolved = false) {
  const out = new Map();
  const startSyms = [...set].flatMap(symsOf);
  const startIds = new Set(startSyms.map((s) => s.id));
  const unresolvedAcc = trackUnresolved ? { count: 0 } : null;
  let edge = startSyms;
  for (let d = 1; d <= depth && edge.length > 0; d++) {
    const following = [];
    for (const s of edge) {
      for (const { to, site, note } of nextFn(s, unresolvedAcc)) {
        const had = out.get(to.id);
        if (had) {
          if (site && !had.sites.some((x) => x.path === site.path && x.line === site.line)) {
            had.sites.push(site);
          }
          continue;
        }
        if (startIds.has(to.id) && d > 1) continue;
        const p = makePlaceFromSym(to, site ? [site] : []);
        const levelNote = depth > 1 ? (d === 1 ? "level 1" : `level ${d}, via ${s.qual}`) : "";
        p.note = [levelNote, note || ""].filter(Boolean).join(", ") || undefined;
        out.set(to.id, p);
        following.push(to);
      }
    }
    edge = following;
  }
  const result = makeSet(out.values(), how, set);
  if (unresolvedAcc) result.unresolved = unresolvedAcc.count;
  return result;
}

function normalizeHierarchyDir(raw) {
  const s = String(raw || "both").trim().toLowerCase();
  if (/^(up|super|supers|supertypes?|parents?|bases?|ancestors?)$/.test(s)) return "supertypes";
  if (/^(down|sub|subs|subtypes?|children|derived|descendants?)$/.test(s)) return "subtypes";
  return "both";
}

function normalizeCallGraphDir(raw) {
  const s = String(raw || "both").trim().toLowerCase();
  if (/^(in|incoming|up|callers?)$/.test(s)) return "callers";
  if (/^(out|outgoing|down|callees?)$/.test(s)) return "callees";
  return "both";
}

const METHODS = {
  callers(depth = 1) {
    const res = stepGraph(this, `callers of ${this.how}`, Number(depth) || 1, callersOf, true);
    if (res.length === 0 && this.length > 0 && [...this].every((p) => isTypeKind(p.kind))) {
      __host.note(`${this.how} is a type, not a function; try .refs() for usages or .members().callers() for method callers.`);
    }
    return res;
  },
  callees(depth = 1) {
    const res = stepGraph(this, `calls made by ${this.how}`, Number(depth) || 1, calleesOf, false);
    if (res.length === 0 && this.length > 0 && [...this].every((p) => isTypeKind(p.kind))) {
      __host.note(`${this.how} is a type, not a function; try .members().callees() for calls made by its methods.`);
    }
    return res;
  },
  refs(namespace) {
    const out = [];
    let unresolved = 0;
    const ns = typeof namespace === "string" && namespace.length > 0 ? namespace : null;
    for (const s of [...this].flatMap(symsOf)) {
      for (const d of [s, ...declaredTraitMethods(s)]) {
        const inc = ns ? getRefsToNs(d.id, ns) : getRefsTo(d.id);
        unresolved += inc.unresolved || 0;
        for (const r of inc.refs) {
          const p = linePlace(r.path, r.line);
          if (r.from_id) {
            const cached = symByIdCache.get(r.from_id);
            p.owner = cached && cached.path === r.path ? cached.qual : r.from_id;
          }
          out.push(p);
        }
      }
    }
    const label = ns ? `references (${ns}) to ${this.how}` : `references to ${this.how}`;
    const res = makeSet(out, label, this);
    res.unresolved = unresolved;
    return res;
  },
  impls() {
    const res = stepGraph(this, `implementations of ${this.how}`, 1, implsOf, false);
    if (
      res.length === 0 &&
      this.length > 0 &&
      [...this].every((p) => /^(struct|class|enum|union)$/.test(p.kind || ""))
    ) {
      __host.note(
        `${this.how} is a concrete type; .impls() finds implementors of a trait/interface. Try .supertypes() or .refs() to see traits/interfaces it implements.`,
      );
    }
    return res;
  },
  members() {
    const out = [];
    for (const p of this) {
      if (p.kind === "file") {
        for (const s of getByFile(p.path)) {
          if (s.kind === "field" || s.kind === "term") continue;
          out.push(makePlaceFromSym(s));
        }
      } else if (p.sym) {
        for (const cid of (p.sym.children_ids || [])) {
          const c = getSymById(cid);
          if (c) out.push(makePlaceFromSym(c));
        }
        for (const s of getByFile(p.sym.path)) {
          if (s.id === p.sym.id) continue;
          if (/^(param|parameter|var|variable|local)$/.test(s.kind)) continue;
          const isDirectChild = s.parent_id === p.sym.id;
          const isOwnedInSpan =
            !s.parent_id &&
            s.owner === p.sym.name &&
            s.line >= p.sym.line &&
            s.end <= p.sym.end;
          if (isDirectChild || isOwnedInSpan) out.push(makePlaceFromSym(s));
        }
        for (const m of getTypeMembers(p.sym.id)) {
          out.push(makePlaceFromSym(m));
        }
      }
    }
    return makeSet(out, `members of ${this.how}`, this);
  },
  parent() {
    const out = [];
    for (const p of this) {
      if (p.sym && p.sym.parent_id) {
        const par = getSymById(p.sym.parent_id);
        out.push(par ? makePlaceFromSym(par) : filePlace(p.path));
      } else if (!p.sym) {
        const par = symAt(p.path, p.line);
        out.push(par ? makePlaceFromSym(par) : filePlace(p.path));
      } else {
        out.push(filePlace(p.path));
      }
    }
    return makeSet(out, `around ${this.how}`, this);
  },
  importers() {
    const out = new Map();
    for (const p of this) {
      const server = getFileImports(p.path);
      if (server === null) continue;
      if (server.supported) {
        for (const e of (server.edges || [])) {
          if (e.to !== p.path || e.from === p.path) continue;
          if (!out.has(e.from)) {
            const f = filePlace(e.from);
            f.note = e.import_path || undefined;
            out.set(e.from, f);
          }
        }
        continue;
      }
      const syms = p.kind === "file" ? getByFile(p.path) : symsOf(p);
      for (const s of syms) {
        for (const r of getRefsTo(s.id).refs) {
          if (r.path === p.path) continue;
          let f = out.get(r.path);
          if (!f) {
            f = filePlace(r.path);
            out.set(r.path, f);
          }
          if (f.sites.length < 3) f.sites.push({ path: r.path, line: r.line });
        }
      }
    }
    return makeSet(out.values(), `files that use ${this.how}`, this);
  },
  imports() {
    const out = new Map();
    for (const p of this) {
      const server = getFileImports(p.path);
      if (server === null) continue;
      if (server.supported) {
        for (const e of (server.edges || [])) {
          if (e.from !== p.path || e.to === p.path) continue;
          if (!out.has(e.to)) {
            const f = filePlace(e.to);
            f.note = e.import_path || undefined;
            out.set(e.to, f);
          }
        }
        continue;
      }
      for (const s of getByFile(p.path)) {
        for (const r of getRefsFrom(s.id)) {
          const to = getSymById(r.sym_id);
          if (to && to.path !== p.path && !out.has(to.path)) {
            out.set(to.path, filePlace(to.path));
          }
        }
      }
    }
    return makeSet(out.values(), `files that ${this.how} uses`, this);
  },
  supertypes(depth = 4) {
    return typeHierarchyPlaces(this, "supertypes", Number(depth) || 4);
  },
  subtypes(depth = 4) {
    return typeHierarchyPlaces(this, "subtypes", Number(depth) || 4);
  },
  hierarchy(direction = "both", depth = 4) {
    return typeHierarchyPlaces(this, normalizeHierarchyDir(direction), Number(depth) || 4, true);
  },
  callGraph(direction = "both", depth = 2) {
    const syms = [...this].flatMap(symsOf);
    const dir = normalizeCallGraphDir(direction);
    const dep = Number(depth) || 2;
    const nodePlaces = [];
    const edges = [];
    const seenEdges = new Set();
    for (const sym of syms) {
      const g = getCallGraph(sym.id, dir, dep);
      for (const s of (g.nodes || [])) nodePlaces.push(makePlaceFromSym(s));
      for (const e of (g.edges || [])) {
        const key = `${e.from}\0${e.to}`;
        if (!seenEdges.has(key)) {
          seenEdges.add(key);
          edges.push(e);
        }
      }
    }
    const res = makeSet(nodePlaces, `call graph of ${this.how}`, this);
    res.edges = edges;
    return res;
  },
  reaches() {
    const out = new Set();
    for (const s of [...this].flatMap(symsOf)) {
      for (const b of getFlowReaches(s.qual || s.name)) out.add(b);
    }
    return [...out];
  },
  flowsInto() {
    const out = new Set();
    for (const s of [...this].flatMap(symsOf)) {
      for (const b of getFlowInto(s.qual || s.name)) out.add(b);
    }
    return [...out];
  },
  flowsTo(target) {
    const fromSyms = [...this].flatMap(symsOf);
    const toSyms = typeof target === "string" ? [{ qual: target }] : [...toPlaces(target)].flatMap(symsOf);
    const fromName = fromSyms[0] ? (fromSyms[0].qual || fromSyms[0].name) : String(this.how || "");
    const toName = toSyms[0] ? (toSyms[0].qual || toSyms[0].name) : String(target || "");
    return flowsBetween(fromName, toName);
  },
  externalLinks() {
    const seen = new Set();
    const out = [];
    for (const p of this) {
      if (!p.path || seen.has(p.path)) continue;
      seen.add(p.path);
      for (const link of getExternalLinks(p.path)) out.push(link);
    }
    return out;
  },
  tests(depth = 3) {
    const all = stepGraph(this, "", Number(depth) || 3, callersOf, false);
    return makeSet([...all].filter((p) => p.isTest && callable(p)), `tests that reach ${this.how}`, this);
  },
  pathTo(target) {
    const goalSyms = [...toPlaces(target)].flatMap(symsOf);
    const goalIds = new Set(goalSyms.map((s) => s.id));
    const hereSyms = [...this].flatMap(symsOf);
    const hereIds = new Set(hereSyms.map((s) => s.id));
    const label = typeof target === "string" ? target : (target && target.how) || "target";

    if (hereSyms.length === 1 && goalSyms.length === 1) {
      const direct = getCallPath(hereSyms[0].id, goalSyms[0].id);
      if (Array.isArray(direct) && direct.length > 0) {
        return makeSet(
          direct.map((s) => makePlaceFromSym(s)),
          `call chain between ${this.how} and ${label}`,
          this,
        );
      }
      const reverse = getCallPath(goalSyms[0].id, hereSyms[0].id);
      if (Array.isArray(reverse) && reverse.length > 0) {
        __host.note(`${label} calls ${this.how}, not the reverse: the chain runs from ${label}.`);
        return makeSet(
          reverse.map((s) => makePlaceFromSym(s)),
          `call chain between ${this.how} and ${label}`,
          this,
        );
      }
    }

    const walk = (fromList, toIdSet) => {
      const prev = new Map(fromList.map((s) => [s.id, null]));
      let edge = fromList;
      while (edge.length > 0) {
        const next = [];
        for (const s of edge) {
          if (toIdSet.has(s.id)) {
            const chain = [];
            let cur = s;
            while (cur) {
              const b = prev.get(cur.id);
              chain.unshift(makePlaceFromSym(cur, b ? [b.site] : []));
              cur = b ? b.s : null;
            }
            return chain;
          }
          for (const { to, site } of calleesOf(s)) {
            if (!prev.has(to.id)) {
              prev.set(to.id, { s, site });
              next.push(to);
            }
          }
        }
        edge = next;
      }
      return null;
    };

    const down = walk(hereSyms, goalIds);
    const up = down ? null : walk(goalSyms, hereIds);
    if (up) {
      __host.note(`${label} calls ${this.how}, not the reverse: the chain runs from ${label}.`);
    }
    return makeSet(down || up || [], `call chain between ${this.how} and ${label}`, this);
  },
  in(...args) {
    if (this._scan) {
      const specs = encodeScanFilters(args);
      if (specs !== null) {
        const kept = __host.scanFilter(this._scan.id, __jsonStringify(specs), true);
        return makeScanSet(kept, this.how, this);
      }
    }
    const pred = matcher(args);
    return makeSet([...this].filter(pred), this.how, this);
  },
  not(...args) {
    if (this._scan) {
      const specs = encodeScanFilters(args);
      if (specs !== null) {
        const prevLen = this._scan.len;
        const kept = __host.scanFilter(this._scan.id, __jsonStringify(specs), false);
        const label =
          prevLen === kept.len
            ? this.how
            : `${this.how}, without ${args.map((x) => (typeof x === "string" ? x : "the exclusion")).join(", ")} (${prevLen - kept.len} dropped)`;
        return makeScanSet(kept, label, this);
      }
    }
    const pred = matcher(args);
    const kept = [...this].filter((p) => !pred(p));
    const label =
      this.length === kept.length
        ? this.how
        : `${this.how}, without ${args.map((x) => (typeof x === "string" ? x : "the exclusion")).join(", ")} (${this.length - kept.length} dropped)`;
    return makeSet(kept, label, this);
  },
  kind(...ks) {
    const want = new Set(ks.flat().flatMap((x) => __host.expandKinds(String(x))));
    const from =
      !want.has("file") && this.length > 0 && [...this].every((p) => p.kind === "file")
        ? METHODS.members.call(this)
        : this;
    return makeSet([...from].filter((p) => want.has(p.kind)), `${from.how}, ${ks.flat().join("/")} only`, this);
  },
  filter(fn) {
    if (this._scan) {
      const kept = [];
      for (let i = 0; i < this._scan.len; i++) {
        const h = __host.scanGet(this._scan.id, i);
        if (!h) break;
        const wp = scanHitPlace(h, true);
        if (fn(wp, i)) kept.push(wp);
      }
      return makeSet(kept, `${this.how}, filtered`, this);
    }
    const kept = [...this].filter((p, i) => fn(p, i));
    if (kept.length === 0 && this.length > 0 && [...this].every((p) => p.kind === "file")) {
      const inner = METHODS.members.call(this);
      const innerKept = [...inner].filter((p, i) => fn(p, i));
      if (innerKept.length > 0) return makeSet(innerKept, `${inner.how}, filtered`, this);
    }
    return makeSet(kept, `${this.how}, filtered`, this);
  },
  and(other) {
    const ks = new Set([...toPlaces(other)].map(placeKey));
    const label = (other && other.how) || String(other);
    return makeSet([...this].filter((p) => ks.has(placeKey(p))), `${this.how} AND ${label}`, this);
  },
  minus(other) {
    const ks = new Set([...toPlaces(other)].map(placeKey));
    const label = (other && other.how) || String(other);
    return makeSet([...this].filter((p) => !ks.has(placeKey(p))), `${this.how} MINUS ${label}`, this);
  },
  or(...others) {
    const extra = others.flatMap((x) => [...toPlaces(x)]);
    const label = others.map((x) => (x && x.how) || String(x)).join(" OR ");
    return makeSet([...this, ...extra], `${this.how} OR ${label}`, this);
  },
  first(n = 1) {
    const count = parseNonNegInt(n, 1);
    if (this._scan) {
      const prevLen = this._scan.len;
      const sliced = __host.scanSlice(this._scan.id, count);
      const label = prevLen > count ? `${this.how}, first ${count} of ${prevLen}` : this.how;
      const out = makeScanSet(sliced, label, this);
      out.part = this.part || prevLen > count;
      return out;
    }
    const label = this.length > count ? `${this.how}, first ${count} of ${this.length}` : this.how;
    const out = makeSet([...this].slice(0, count), label, this);
    out.part = this.part || this.length > count;
    return out;
  },
  slice(start, end) {
    const all = [...this];
    const kept = end === undefined ? all.slice(start) : all.slice(start, end);
    const trimmed = kept.length < all.length;
    const label = trimmed ? `${this.how}, slice (${kept.length} of ${all.length})` : this.how;
    const out = makeSet(kept, label, this);
    out.part = this.part || trimmed;
    return out;
  },
  sort(fn) {
    return makeSet([...this].sort(fn), this.how, this);
  },
  lines() { return withLevel(this, "line"); },
  sigs() { return withLevel(this, "sig"); },
  body() { return withLevel(this, "body"); },
  around(n = 3) { return withLevel(this, "around", parseNonNegInt(n, 3)); },
};

function withLevel(set, level, pad) {
  const out = set._scan ? makeScanSet(set._scan, set.how, set) : makeSet([...set], set.how, set);
  out.level = level;
  if (pad !== undefined) out.pad = pad;
  return out;
}

const LAZY_META_PROPS = new Set([
  "_scan", "how", "level", "pad", "exact", "part", "misses", "unresolved",
  "roots", "complete", "caveat", "types", "relations", "edges",
]);

function wrap(set) {
  return new Proxy(set, {
    get(target, prop, receiver) {
      if (typeof prop === "symbol") {
        if (prop === Symbol.iterator && target._scan) materialize(target);
        return Reflect.get(target, prop, receiver);
      }
      if (prop === "length") return target._scan ? target._scan.len : target.length;
      if (prop === "nodes" && __hasOwn.call(target, "edges")) return receiver;
      if (LAZY_META_PROPS.has(prop)) return target[prop];
      const name = __hasOwn.call(METHODS, prop)
        ? prop
        : __hasOwn.call(ALIAS, prop)
          ? ALIAS[prop]
          : undefined;
      if (name) return (...args) => METHODS[name].apply(receiver, args);
      if (prop === "then" || prop === "toJSON") return undefined;
      if (prop === "constructor") return target.constructor;
      if (target._scan && /^\d+$/.test(prop)) {
        const h = __host.scanGet(target._scan.id, Number(prop));
        return h ? scanHitPlace(h, true) : undefined;
      }
      if (target._scan && target._scan.len === 1 && PLACE_PROPS.test(prop)) {
        const h = __host.scanGet(target._scan.id, 0);
        if (h) return scanHitPlace(h)[prop];
      }
      if (target._scan) materialize(target);
      if (prop in target) return Reflect.get(target, prop, receiver);
      if (/^\d+$/.test(prop)) return undefined;
      if (target.length === 1 && prop in target[0]) return target[0][prop];
      if (PLACE_PROPS.test(prop)) {
        throw new Error(`${target.how || "this"} is ${target.length} places; .${prop} needs one. Use .map(p => p.${prop}).`);
      }
      throw new Error(`Places has no .${prop}. It has: ${Object.keys(METHODS).map((m) => "." + m).join(" ")}`);
    },
  });
}

function lookupString(raw) {
  const q = raw.trim().replace(/^`|`$/g, "").replace(/\(\)$/, "").replace(/\\/g, "/").replace(/^(?:\.\/)+/, "");
  const files = allFiles();
  const loc = /^(.+?\.\w+):(\d+)(?:([-:])(\d+))?$/.exec(q);
  const filePart = loc ? loc[1] : q;
  const matchedFiles = files.filter((f) => f === filePart || f.endsWith("/" + filePart));
  if (loc && matchedFiles.length > 0) {
    return {
      found: matchedFiles.map((f) => {
        const a = Number(loc[2]);
        const maxLen = Math.max(1, fileLines(f).length);
        const b = loc[3] === "-" ? Math.min(Number(loc[4] || a), maxLen) : a;
        return linePlace(f, a, Math.max(a, b));
      }),
    };
  }
  if (matchedFiles.length > 0) {
    return { found: matchedFiles.map(filePlace) };
  }
  if (/[*?]/.test(q) && !/\s/.test(q)) {
    const matched = files.filter((f) => __host.glob(q, f));
    if (matched.length > 0) return { found: matched.map(filePlace) };
  }
  if (/\/$/.test(q) || files.some((f) => f.startsWith(q + "/"))) {
    const dir = q.replace(/\/+$/, "") + "/";
    const matched = files.filter((f) => f.startsWith(dir));
    return { found: matched.map(filePlace), note: matched.length ? undefined : `no directory ${dir}` };
  }
  if (/\s/.test(q)) {
    const decl = /^(?:pub(?:\([^)]*\))?\s+)?(?:async\s+|const\s+|unsafe\s+)*(fn|struct|enum|trait|type|mod|const|static|impl|class|interface)\s+([\w:.]+)$/.exec(q);
    if (decl) {
      const r = lookupString(decl[2]);
      if (r.found.length > 0 && !r.ranked) return r;
    }
    const hits = getByMeaning(q).map((h) => {
      if (h.sym) {
        indexSyms([h.sym]);
        if (h.sym.kind !== "mod") return makePlaceFromSym(h.sym);
      }
      if (byFileCache.has(h.path)) {
        const s = outerSym(symAt(h.path, h.line));
        if (s && s.kind !== "mod") return makePlaceFromSym(s);
      }
      const endLine = h.end ? Math.min(h.end, h.line + 40) : h.line + 8;
      return linePlace(h.path, h.line, endLine);
    });
    return { found: hits, ranked: true };
  }
  if (q.includes("|")) {
    const each = q.split("|").map(lookupString);
    return {
      found: each.flatMap((e) => e.found),
      note: each.map((e) => e.note).filter(Boolean).join(" ") || undefined,
    };
  }
  const dotIdx = q.lastIndexOf(".");
  const hasKnownExt =
    !q.includes("::") &&
    dotIdx > 0 &&
    dotIdx < q.length - 1 &&
    knownExtensions().has(q.slice(dotIdx + 1).toLowerCase());
  if (loc || q.includes("/") || /[?*]/.test(q) || hasKnownExt) {
    return { found: [], note: `no file matches \`${q}\`.` };
  }
  const parts = q.replace(/^crate::/, "").replace(/\./g, "::").split("::").filter(Boolean);
  const name = parts.at(-1) || q;
  const before = parts.slice(0, -1);
  const res = getByName(name);
  let candidates = res.syms;
  if (before.length > 0) {
    candidates = candidates.filter((s) => {
      const pathParts = s.path.replace(/\.\w+$/, "").split("/");
      const qualParts = (s.qual || "").replace(/\./g, "::").split("::").filter(Boolean);
      const hay = new Set([
        ...pathParts,
        ...pathParts.map((seg) => seg.replace(/-/g, "_")),
        s.owner,
        ...qualParts,
      ]);
      let pid = s.parent_id;
      let guard = 0;
      while (pid && guard++ < 12) {
        const par = getSymById(pid);
        if (!par) break;
        hay.add(par.name);
        pid = par.parent_id;
      }
      return before.every((b) => hay.has(b) || b === "self" || b === "super");
    });
  }
  candidates = candidates.filter((s) => s.kind !== "term" || s.owner);
  if (candidates.length > 0) {
    const wantOwner = before.length > 0 ? before.at(-1) : null;
    const sorted = [...candidates].sort(
      (a, b) =>
        (wantOwner ? Number(b.owner === wantOwner) - Number(a.owner === wantOwner) : 0) ||
        Number(/field|variant/.test(a.kind)) - Number(/field|variant/.test(b.kind)) ||
        Number(Boolean(a.is_test)) - Number(Boolean(b.is_test)),
    );
    return { found: sorted.map((s) => makePlaceFromSym(s)) };
  }
  const near = res.similar || [];
  let hint = "";
  if (/[^\w:.$]/.test(q)) {
    const escaped = q.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    hint += ` For literal text, use find(/${escaped}/).`;
  }
  if (near.length > 0) {
    hint += ` Similar: ${near.map((s) => `${s.qual} (${s.path}:${s.line})`).join(", ")}.`;
  } else if (!hint) {
    hint = ` Try symbols("${name}") or find(/${name}/).`;
  }
  return { found: [], note: `no declaration is named \`${q}\`.${hint}` };
}

function find(...args) {
  const flat = args.flat();
  if (flat.length === 1 && isRegex(flat[0])) {
    const a = flat[0];
    const scan = __host.regexSearch(a.source, a.flags.replace(/[gy]/g, ""));
    return makeScanSet(scan, String(a));
  }
  const exactFound = [];
  const rankedFound = [];
  const misses = [];
  let ranked = false;
  for (const a of flat) {
    if (typeof a === "string") {
      const r = lookupString(a);
      if (r.ranked) {
        ranked = true;
        rankedFound.push(...r.found);
      } else {
        exactFound.push(...r.found);
      }
      if (r.note) misses.push(r.note);
    } else if (isRegex(a)) {
      const scan = __host.regexSearch(a.source, a.flags.replace(/[gy]/g, ""));
      const hits = __host.scanItems(scan.id);
      for (const h of hits) exactFound.push(scanHitPlace(h));
    } else if (a && typeof a === "object") {
      exactFound.push(...toPlaces(a));
    }
  }
  const label = flat.map((a) => (typeof a === "string" ? a : String(a))).join(", ");
  const out = makeSet([...exactFound, ...rankedFound], label);
  out.exact = !ranked;
  out.misses = misses;
  return out;
}

function changed(rev = "HEAD") {
  const hunks = __host.gitChanged(String(rev));
  const out = [];
  for (const h of hunks) {
    const s = outerSym(symAt(h.path, h.start));
    if (s && s.kind !== "mod") {
      out.push(makePlaceFromSym(s, [{ path: h.path, line: h.start }]));
    } else {
      out.push(linePlace(h.path, h.start, h.end));
    }
  }
  return makeSet(out, `changed since ${rev}`);
}

function typeHierarchyPlaces(set, direction, depth, attachMeta = false) {
  const out = [];
  let incomplete = false;
  const allRoots = new Set();
  const allTypes = [];
  const allRelations = [];
  const seenTypeIds = new Set();
  let firstCaveat = null;
  for (const s of [...set].flatMap(symsOf)) {
    const h = getTypeHierarchy(s.id, direction, depth);
    if (h.caveat) {
      if (!firstCaveat) firstCaveat = h.caveat;
      __host.note(h.caveat);
    }
    if (h.complete === false) incomplete = true;
    const roots = new Set(h.roots || []);
    for (const r of roots) allRoots.add(r);
    for (const edge of (h.edges || [])) allRelations.push(edge);
    for (const node of (h.nodes || [])) {
      if (!seenTypeIds.has(node.identity)) {
        seenTypeIds.add(node.identity);
        allTypes.push(node);
      }
      if (roots.has(node.identity)) continue;
      if (node.path) {
        const symId = node.qualified_name || node.name || node.identity;
        const cached = getSymById(symId);
        const sym = cached || {
          id: symId,
          name: node.name || symId,
          owner: "",
          qual: symId,
          kind: node.kind || "type",
          path: node.path,
          line: node.line || 1,
          end: node.end || node.line || 1,
          sig: `${node.kind || "type"} ${symId}`,
          is_test: isTestPath(node.path),
          parent_id: null,
          impl_ids: [],
          children_ids: [],
        };
        const p = makePlaceFromSym(sym);
        if (node.external) p.note = "external";
        out.push(p);
      } else {
        out.push({
          name: node.name || node.identity,
          owner: "",
          kind: node.kind || "type",
          path: "external",
          line: 1,
          end: 1,
          sig: `${node.kind || "type"} ${node.qualified_name || node.name || node.identity}`,
          isTest: false,
          sym: undefined,
          sites: [],
          note: "external",
          _inlineText: `${node.kind || "type"} ${node.qualified_name || node.name || node.identity}`,
          get text() { return this._inlineText; },
        });
      }
    }
  }
  const label = attachMeta ? `type hierarchy (${direction}) of ${set.how}` : `${direction} of ${set.how}`;
  const res = makeSet(out, label, set);
  if (incomplete) res.part = true;
  if (attachMeta) {
    res.roots = [...allRoots];
    res.complete = !incomplete;
    res.caveat = firstCaveat;
    res.types = allTypes;
    res.relations = allRelations;
  }
  return res;
}

function makeSearchPlace(hit) {
  const path = hit.path || `${hit.domain_id}:${hit.id}`;
  const line = hit.line || 1;
  const end = hit.end || line;
  const firstLine = (hit.snippet || "").split("\n").find((l) => l.trim().length > 0) || path;
  if (hit.path && hit.domain_id === "code") {
    const s = outerSym(symAt(hit.path, line));
    if (s && s.kind !== "mod") {
      const p = makePlaceFromSym(s);
      p.domain = hit.domain_id;
      p.score = hit.score;
      p.codebaseId = hit.codebase_id || null;
      p._inlineText = hit.snippet || null;
      return p;
    }
  }
  const p = {
    name: hit.symbol || hit.qualified_symbol || path,
    owner: hit.domain_id === "code" ? "" : hit.domain_id,
    kind: hit.kind || hit.domain_id || "block",
    path,
    line,
    end,
    sig: firstLine.trim(),
    isTest: hit.path ? isTestPath(hit.path) : false,
    sym: undefined,
    sites: [],
    note: hit.codebase_id ? `codebase=${hit.codebase_id}` : undefined,
    domain: hit.domain_id,
    score: hit.score,
    codebaseId: hit.codebase_id || null,
    _inlineText: hit.snippet || "",
    get text() {
      if (hit.path) {
        const local = fileLines(hit.path);
        if (local.length > 0) return local.slice(line - 1, end).join("\n");
      }
      return this._inlineText || "";
    },
  };
  return p;
}

function search(query, opts = {}) {
  const q = String(query ?? "").trim();
  if (!q) {
    __host.note('search(query) requires a non-empty query.');
    return makeSet([], 'search ""');
  }
  const o = opts && typeof opts === "object" ? opts : {};
  const rawFilters = o.filters
    ? Array.isArray(o.filters)
      ? o.filters
      : [o.filters]
    : null;
  const spec = {
    query: q,
    top_k: Number(o.topK ?? o.top_k ?? 10) || 10,
    domains: toList(o.domains || o.domain),
    scope: o.scope ? String(o.scope) : null,
    codebase_ids: toList(o.codebases || o.codebaseIds || o.codebase_ids),
    kinds: toList(o.kinds || o.kind),
    prefer: o.prefer ? String(o.prefer) : null,
    filters_json: rawFilters ? __jsonStringify(rawFilters) : null,
  };
  const hits = getSearch(spec);
  const places = hits.map(makeSearchPlace);
  const out = makeSet(places, `search "${spec.query}"`);
  out.exact = false;
  return out;
}

function symbols(query, opts = {}) {
  const q = String(query ?? "").trim();
  if (!q) {
    __host.note('symbols(query) requires a non-empty query; to list symbols in a file use find("path").members().');
    return makeSet([], 'symbols matching ""');
  }
  const o = opts && typeof opts === "object" ? opts : {};
  const rawMode = String(o.mode || "Substring");
  const mode = rawMode.charAt(0).toUpperCase() + rawMode.slice(1).toLowerCase();
  const rawPrefix = o.in || o.pathPrefix || o.path_prefix;
  const pathPrefix = rawPrefix ? normPath(rawPrefix) : "";
  const spec = {
    query: q,
    mode,
    kinds: toList(o.kinds || o.kind),
    path_prefix: pathPrefix || null,
    project: o.project ? String(o.project) : null,
    language: o.language ? String(o.language) : null,
    limit: Number(o.limit ?? 50) || 50,
  };
  const syms = getSymbolSearch(spec);
  return makeSet(syms.map((s) => makePlaceFromSym(s)), `symbols matching "${spec.query}"`);
}

function at(path, line, col) {
  const p = normPath(path);
  const ln = Number(line) || 1;
  const column = col !== undefined && col !== null ? Number(col) : undefined;
  const sym = getSymbolAt(p, ln, column);
  const loc = column ? `${p}:${ln}:${column}` : `${p}:${ln}`;
  return makeSet(sym ? [makePlaceFromSym(sym)] : [], `symbol at ${loc}`);
}

function reaches(from) {
  return getFlowReaches(String(from || ""));
}

function flowsInto(to) {
  return getFlowInto(String(to || ""));
}

function flowsBetween(from, to) {
  const f = String(from || "");
  const t = String(to || "");
  const syms = getFlowBetween(f, t);
  return makeSet(syms.map((s) => makePlaceFromSym(s)), `data flow from ${f} to ${t}`);
}

const repo = __freeze({
  unused(page = 0, pageSize = 50) {
    const pg = Number(page) || 0;
    const size = Number(pageSize) || 50;
    const data = memo(unusedCache, `${pg}\0${size}`, () => __host.unused(pg, size));
    const items = (data.items || []).map((entry) => {
      if (entry.symbol) symByIdCache.set(entry.symbol.id, entry.symbol);
      const p = makePlaceFromSym(entry.symbol);
      p.note = [entry.reason, entry.caveat].filter(Boolean).join(" — ") || undefined;
      return p;
    });
    const set = makeSet(items, `unused definitions (page ${data.page || pg}, total ${data.total || 0})`);
    set.part = true;
    return { page: data.page || pg, total: data.total || 0, items: set };
  },
  cycles() {
    if (cachedCycles === null) cachedCycles = __host.cycles();
    return cachedCycles.map((c) => {
      indexSyms(c.symbols);
      return makeSet((c.symbols || []).map((s) => makePlaceFromSym(s)), `cycle ${c.index}`);
    });
  },
  duplicates() {
    if (cachedDuplicates === null) cachedDuplicates = __host.duplicates();
    return cachedDuplicates.map((c) => {
      indexSyms(c.symbols);
      return {
        index: c.index,
        hash: c.hash || null,
        places: makeSet((c.symbols || []).map((s) => makePlaceFromSym(s)), `duplicate group ${c.index}`),
      };
    });
  },
  imports(path = "") {
    const server = getFileImports(normPath(path));
    return server && server.edges ? server.edges : [];
  },
  externalLinks(path) {
    const clean = path ? normPath(path) : "";
    return getExternalLinks(clean || undefined);
  },
  symbolEdges(path) {
    const clean = path ? normPath(path) : "";
    return getSymbolEdges(clean || undefined);
  },
  projects() {
    if (cachedProjects === null) cachedProjects = __host.projects();
    return cachedProjects;
  },
  domains() {
    if (cachedDomains === null) cachedDomains = __host.domains();
    return cachedDomains;
  },
  codebases() {
    if (cachedCodebases === null) cachedCodebases = __host.codebases();
    return cachedCodebases;
  },
  status() {
    if (cachedStatus === null) cachedStatus = __host.status();
    return cachedStatus;
  },
  files(filter, page = 0, pageSize = 500) {
    const f = filter ? String(filter) : "";
    const pg = Number(page) || 0;
    const size = Number(pageSize) || 500;
    return memo(serverFilesCache, `${f}\0${pg}\0${size}`, () =>
      __host.serverFiles(f || null, pg, size),
    );
  },
  tree(prefix, maxDepth) {
    if (cachedFileTree === null) cachedFileTree = __host.fileTree();
    const { prefix: clean, maxDepth: depth } = parseTreeArgs(prefix, maxDepth);
    if (!clean && depth === null) return tagTreeResult(cachedFileTree);
    const matched = filterTreeNodes(cachedFileTree, clean, depth);
    if (clean && cachedFileTree.length > 0 && matched.length === 0) {
      __host.note(
        `repo.tree("${clean}") matched no path. Pass a codebase-relative prefix or call repo.tree(1) for top levels.`,
      );
    }
    return tagTreeResult(matched);
  },
  read(path, opts = {}) {
    const o = opts && typeof opts === "object" ? opts : {};
    const lines = Array.isArray(o.lines) ? o.lines : null;
    const bytes = Array.isArray(o.bytes) ? o.bytes : null;
    const spec = {
      path: normPath(path),
      revision: o.rev || o.revision ? String(o.rev || o.revision) : null,
      line_start: lines && lines[0] !== undefined ? Number(lines[0]) : (o.lineStart ? Number(o.lineStart) : null),
      line_end: lines && lines[1] !== undefined ? Number(lines[1]) : (o.lineEnd ? Number(o.lineEnd) : null),
      byte_start: bytes && bytes[0] !== undefined ? Number(bytes[0]) : (o.byteStart !== undefined ? Number(o.byteStart) : null),
      byte_end: bytes && bytes[1] !== undefined ? Number(bytes[1]) : (o.byteEnd !== undefined ? Number(o.byteEnd) : null),
    };
    const raw = __jsonStringify(spec);
    return memo(serverReadCache, raw, (k) => __host.serverRead(k));
  },
  grep(pattern, opts = {}) {
    const o = opts && typeof opts === "object" ? opts : {};
    const isRe = isRegex(pattern);
    const pat = isRe ? pattern.source : String(pattern || "");
    const rawPath = o.path || o.in;
    const cleanPath = rawPath ? normPath(rawPath) : "";
    const spec = {
      pattern: pat,
      regex: o.regex !== undefined ? Boolean(o.regex) : isRe,
      ignore_case: o.ignoreCase !== undefined ? Boolean(o.ignoreCase) : (isRe && pattern.flags.includes("i")),
      path: cleanPath || null,
      max: Number(o.max ?? 100) || 100,
    };
    const raw = __jsonStringify(spec);
    const hits = memo(serverGrepCache, raw, (k) => __host.serverGrep(k));
    const places = hits.map((h) => {
      const p = scanHitPlace(h);
      p._inlineText = h.text;
      return p;
    });
    return makeSet(places, `server grep ${pat}`);
  },
});

const PLAN_RESULT = Symbol("planResult");

function planResult(data, label) {
  const sites = data.uncertain.map((site) => {
    const p = linePlace(site.path, site.line, site.end);
    p.note = site.note;
    return p;
  });
  const out = { ...data, uncertain: makeSet(sites, `uncertain sites of ${label}`) };
  __defineProperty(out, PLAN_RESULT, { value: true });
  return out;
}

// An option in camelCase is the snake_case field of the change. The host
// refuses a field that the change does not have.
function planChange(op, target, fields, opts) {
  let name = target;
  let label = target;
  if (typeof target !== "string") {
    const places = toPlaces(target);
    const names = new Set([...places].flatMap(symsOf).map((s) => s.qual));
    label = places.how || "the target";
    if (names.size !== 1) {
      const reason = `${label} is ${names.size} declarations; a plan needs one.`;
      const refusals = [{ code: "not_one_target", reason }];
      return planResult({ applicable: false, refusals, uncertain: [], files: [], diff: "" }, label);
    }
    [name] = names;
  }
  const change = { op, target: name, ...fields };
  for (const [key, value] of Object.entries(opts || {})) {
    if (value !== undefined) change[key.replace(/[A-Z]/g, (c) => `_${c.toLowerCase()}`)] = value;
  }
  return memo(planCache, __jsonStringify(change), (raw) => planResult(__host.plan(raw), `${op} ${label}`));
}

const plan = __freeze({
  rename(target, newName, opts) {
    return planChange("rename", target, { to: newName }, opts);
  },
  delete(target, opts) {
    return planChange("delete", target, {}, opts);
  },
});

function formatPlan(p) {
  return [
    `applicable: ${p.applicable}`,
    ...p.refusals.map((r) => `refused: ${r.code}: ${r.reason}`),
    ...[...p.uncertain].map((s) => `uncertain: ${s.path}:${s.line}  ${s.note}`),
    ...p.files.map((f) => `file: ${f}`),
    p.diff,
  ].filter(Boolean).join("\n");
}

const TREE_PRUNED = Symbol("treePruned");
const TREE_RESULT = Symbol("treeResult");

function tagTreeResult(nodes) {
  const arr = [...nodes];
  __defineProperty(arr, TREE_RESULT, { value: true });
  return arr;
}

function parseTreeArgs(prefix, maxDepth) {
  if (prefix && typeof prefix === "object") {
    const rawPrefix = prefix.prefix ?? prefix.path ?? "";
    const rawDepth = prefix.maxDepth ?? prefix.depth ?? maxDepth;
    return {
      prefix: normPath(rawPrefix),
      maxDepth: parseNonNegInt(rawDepth, null),
    };
  }
  if (typeof prefix === "number" && maxDepth === undefined) {
    return { prefix: "", maxDepth: parseNonNegInt(prefix, null) };
  }
  return {
    prefix: normPath(prefix),
    maxDepth: parseNonNegInt(maxDepth, null),
  };
}

function pruneTreeNode(node, maxDepth) {
  if (maxDepth === null) return node;
  const kids = Array.isArray(node.children) ? node.children : [];
  if (maxDepth <= 0) {
    const out = { ...node, children: [] };
    if (kids.length > 0) {
      __defineProperty(out, TREE_PRUNED, { value: kids.length });
    }
    return out;
  }
  if (kids.length === 0) return { ...node, children: [] };
  return {
    ...node,
    children: kids.map((c) => pruneTreeNode(c, maxDepth - 1)),
  };
}

function filterTreeNodes(nodes, cleanPrefix, maxDepth) {
  if (!Array.isArray(nodes) || nodes.length === 0) return [];
  if (!cleanPrefix) {
    return maxDepth === null ? nodes : nodes.map((n) => pruneTreeNode(n, maxDepth));
  }
  const out = [];
  const walk = (list) => {
    for (const node of list) {
      const p = normPath(node && node.path);
      if (!p) {
        if (Array.isArray(node && node.children)) walk(node.children);
        continue;
      }
      if (p === cleanPrefix || p.startsWith(cleanPrefix + "/")) {
        out.push(pruneTreeNode(node, maxDepth));
      } else if (cleanPrefix.startsWith(p + "/") && Array.isArray(node.children)) {
        walk(node.children);
      }
    }
  };
  walk(nodes);
  return out;
}

function help() {
  return [
    "// TypeScript/JavaScript REPL API declarations",
    "type Query = string | RegExp | Places | Place | Query[];",
    "type FilterArg = string | RegExp | Places | ((p: Place) => unknown);",
    "",
    "interface Place {",
    "  readonly name: string; readonly owner: string; readonly kind: string;",
    "  readonly path: string; readonly line: number; readonly end: number;",
    "  readonly sig: string; readonly text: string; readonly isTest: boolean;",
    "  readonly note?: string;",
    "}",
    "",
    "interface Places extends Array<Place> {",
    "  // Navigate (all return chainable Places)",
    "  callers(depth?: number): Places;        callees(depth?: number): Places;",
    "  refs(namespace?: string): Places;       impls(): Places;",
    "  members(): Places;                      parent(): Places;",
    "  imports(): Places;                      importers(): Places;",
    "  tests(depth?: number): Places;          pathTo(target: Query): Places;",
    "  supertypes(depth?: number): Places;     subtypes(depth?: number): Places;",
    "  hierarchy(dir?: 'supertypes' | 'subtypes' | 'both', depth?: number): TypeHierarchy;",
    "  callGraph(dir?: 'callers' | 'callees' | 'both', depth?: number): CallGraph;",
    "  // Data flow & cross-repo links",
    "  reaches(): string[];                    flowsInto(): string[];",
    "  flowsTo(target: Query): Places;         externalLinks(): ExternalLink[];",
    "  // Narrow & combine",
    "  in(...match: FilterArg[]): Places;      not(...match: FilterArg[]): Places;",
    "  kind(...kinds: string[]): Places;       filter(fn: (p: Place, i: number) => unknown): Places;",
    "  and(other: Query): Places;              minus(other: Query): Places;",
    "  or(...others: Query[]): Places;         first(n?: number): Places;",
    "  slice(start?: number, end?: number): Places; sort(fn?: (a: Place, b: Place) => number): Places;",
    "  // Format",
    "  lines(): Places;  sigs(): Places;  body(): Places;  around(pad?: number): Places;",
    "}",
    "",
    "interface TypeHierarchy extends Places {",
    "  roots: string[]; complete: boolean; caveat: string | null;",
    "  types: TypeNode[]; relations: TypeEdge[];",
    "}",
    "interface CallGraph extends Places {",
    "  nodes: CallGraph; edges: Array<{ from: string; to: string }>;",
    "}",
    "interface TreeNode {",
    "  name: string; path: string; is_directory: boolean;",
    "  size: number | null; status: string | null; skip_note: string | null; children: TreeNode[];",
    "}",
    "",
    "interface Plan {  // a preview: nothing is written",
    "  applicable: boolean; refusals: Array<{ code: string; reason: string }>;",
    "  uncertain: Places; files: string[]; diff: string;",
    "}",
    "interface DeleteOpts { allowUncertain?: boolean; allowPublicWithoutKnownConsumers?: boolean; reflectionPatterns?: string[]; }",
    "interface RenameOpts { allowUncertain?: boolean; includeComments?: boolean; includeStrings?: boolean; includeUnresolvedText?: boolean; }",
    "",
    "interface RepoStatus {  // revision, graph and file counts of `copy`: this checkout, else the canonical copy",
    "  codebase: string; server: string; copy: string | null; revision: string | null; graph_fresh: boolean;",
    "  graph_generation: number | null; graph_materialized_generation: number | null;  // canonical copy only",
    "  embedded_files: number; skipped_files: number; failed_files: number; pending_files: number;",
    "  sync?: {  // absent when semctl does not sync this checkout",
    "    phase: 'idle' | 'queued' | 'registering' | 'syncing' | 'embedding' | 'failed' | 'refused' | 'paused';",
    "    progress?: string; last_error?: string;",
    "    refusal?: { reason: string; next: string }; paused?: { reason: string; next: string };",
    "  };",
    "  copies: Array<{ id: string; source_id: string; is_canonical: boolean; revision: string | null; files: number }>;",
    "}",
    "interface FilePage { page: number; total: number; files: Array<{ path: string; size: number; status: string; skip_note: string | null }>; }",
    "interface ProjectGraph {",
    "  projects: Array<{ kind: string; name: string; root: string; config_file: string | null; file_count: number }>;",
    "  groups: Array<{ kind: string; name: string; root: string; children: string[] }>;",
    "}",
    "interface Domain { id: string; display_name: string; tags: Array<{ name: string; data_type: string; description: string }>; }",
    "interface Codebase {",
    "  id: string; slug: string; display_name: string; source_kind: string; visibility: string; revision: string | null;",
    "  graph_generation: number; graph_materialized_generation: number; graph_fresh: boolean;",
    "}",
    "",
    "interface SearchOpts { topK?: number; domains?: string[]; scope?: string; codebases?: string[]; kinds?: string[]; prefer?: 'code' | 'docs'; filters?: Array<Record<string, unknown>> | Record<string, unknown>; }",
    "interface SymbolOpts { mode?: 'exact' | 'prefix' | 'substring' | 'fuzzy'; kinds?: string[]; in?: string; project?: string; language?: string; limit?: number; }",
    "",
    "declare function find(...args: Query[]): Places;  // exact name, Type::member, path, path:a-b, dir/, glob, /regex/, or phrase",
    "declare function symbols(query: string, opts?: SymbolOpts): Places;",
    "declare function search(query: string, opts?: SearchOpts): Places;",
    "declare function at(path: string, line: number, col?: number): Places;",
    "declare function changed(rev?: string): Places;",
    "declare function reaches(from: string): string[];",
    "declare function flowsInto(to: string): string[];",
    "declare function flowsBetween(from: string, to: string): Places;",
    "declare const plan: {  // target: a qualified name, 'path:line:col', or one Place",
    "  rename(target: string | Place | Places, newName: string, opts?: RenameOpts): Plan;",
    "  delete(target: string | Place | Places, opts?: DeleteOpts): Plan;",
    "};",
    "declare const repo: {",
    "  unused(page?: number, pageSize?: number): { page: number; total: number; items: Places };",
    "  cycles(): Places[];",
    "  duplicates(): Array<{ index: number; hash: string | null; places: Places }>;",
    "  imports(path?: string): Array<{ from: string; to: string; import_path: string | null }>;",
    "  externalLinks(path?: string): ExternalLink[];",
    "  symbolEdges(path?: string): SymbolEdge[];",
    "  projects(): ProjectGraph; domains(): Domain[]; codebases(): Codebase[]; status(): RepoStatus;",
    "  files(filter?: string, page?: number, pageSize?: number): FilePage;",
    "  tree(prefix?: string | number | { path?: string; prefix?: string; maxDepth?: number; depth?: number }, maxDepth?: number): TreeNode[];",
    "  read(path: string, opts?: { rev?: string; lines?: [number, number]; bytes?: [number, number] }): unknown;",
    "  grep(pattern: string | RegExp, opts?: { regex?: boolean; ignoreCase?: boolean; in?: string; max?: number }): Places;",
    "};",
    "// Example: repo.unused(0, 20).items.lines()",
  ].join("\n");
}

function serializePlace(p) {
  const owner = p instanceof LinePlace ? (p._owner || "") : p.owner;
  return {
    name: String(p.name || ""),
    owner: String(owner || ""),
    kind: String(p.kind || ""),
    path: String(p.path || ""),
    line: Number(p.line) || 1,
    end: Number(p.end) || Number(p.line) || 1,
    sig: String(p.sig || ""),
    is_test: Boolean(p.isTest),
    sym_id: p.sym ? p.sym.id : null,
    sites: (p.sites || []).map((s) => ({ path: String(s.path), line: Number(s.line) || 1 })),
    note: p.note || null,
    inline_text: p._inlineText || null,
  };
}

function isTreeNode(x) {
  return (
    Boolean(x) &&
    typeof x === "object" &&
    typeof x.path === "string" &&
    typeof x.name === "string" &&
    typeof x.is_directory === "boolean" &&
    Array.isArray(x.children)
  );
}

function formatByteSize(bytes) {
  if (typeof bytes !== "number" || !Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes < 1024) return `${bytes}B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)}KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)}MB`;
}

function formatTree(nodes) {
  const lines = [];
  const walk = (list, depth) => {
    for (const node of list) {
      const indent = "  ".repeat(depth);
      const label = depth === 0 ? node.path : node.name;
      const slash = node.is_directory ? "/" : "";
      const meta = [];
      if (node.is_directory) {
        const pruned = node[TREE_PRUNED];
        if (typeof pruned === "number" && pruned > 0) {
          meta.push(`(${pruned} ${pruned === 1 ? "entry" : "entries"})`);
        }
      } else {
        const sz = formatByteSize(node.size);
        if (sz) meta.push(sz);
        const unusualStatus =
          node.status && node.status !== "ready" && node.status !== "embedded";
        if (node.skip_note) {
          meta.push(`[${node.status || "skipped"}: ${node.skip_note}]`);
        } else if (unusualStatus) {
          meta.push(`[${node.status}]`);
        }
      }
      lines.push(`${indent}${label}${slash}${meta.length > 0 ? "  " + meta.join("  ") : ""}`);
      if (Array.isArray(node.children) && node.children.length > 0) {
        walk(node.children, depth + 1);
      }
    }
  };
  walk(nodes, 0);
  return lines.join("\n");
}

function isServerFilesPage(x) {
  return (
    Boolean(x) &&
    typeof x === "object" &&
    !Array.isArray(x) &&
    typeof x.total === "number" &&
    typeof x.page === "number" &&
    Array.isArray(x.files) &&
    x.files.every((item) => item && typeof item === "object" && typeof item.path === "string")
  );
}

function formatServerFiles(page) {
  const items = page.files;
  if (items.length === 0) {
    return `// 0 files (total ${page.total})`;
  }
  const lines = [`// ${items.length} of ${page.total} files (page ${page.page})`];
  for (const item of items) {
    const meta = [];
    const sz = formatByteSize(item.size);
    if (sz) meta.push(sz);
    const unusualStatus =
      item.status && item.status !== "ready" && item.status !== "embedded";
    if (item.skip_note) {
      meta.push(`[${item.status || "skipped"}: ${item.skip_note}]`);
    } else if (unusualStatus) {
      meta.push(`[${item.status}]`);
    }
    lines.push(`${item.path}${meta.length > 0 ? "  " + meta.join("  ") : ""}`);
  }
  return lines.join("\n");
}

function formatPlain(v) {
  if (typeof v === "string") return v || '""';
  if (Array.isArray(v) && v.length === 0) return "[] (empty)";
  if (v && v[PLAN_RESULT]) return formatPlan(v);
  if (Array.isArray(v) && v.every((x) => typeof x === "string" || typeof x === "number")) {
    return v.join("\n");
  }
  if (Array.isArray(v) && (v[TREE_RESULT] || v.every(isTreeNode))) {
    return formatTree(v);
  }
  if (isTreeNode(v)) {
    return formatTree([v]);
  }
  if (isServerFilesPage(v)) {
    return formatServerFiles(v);
  }
  try {
    const out = __jsonStringify(
      v,
      (_k, x) =>
        x instanceof Places
          ? [...x].map((p) => `${p.owner ? p.owner + "::" : ""}${p.name} ${p.path}:${p.line}`)
          : x,
      1,
    );
    return out !== undefined ? out : String(v);
  } catch (_e) {
    return String(v);
  }
}

function setMeta(value) {
  return {
    how: value.how || "",
    level: value.level || "auto",
    pad: value.pad ?? 3,
    exact: Boolean(value.exact),
    part: Boolean(value.part),
    misses: value.misses || [],
    unresolved: value.unresolved || 0,
  };
}

function __print(label, value) {
  if (value === undefined) return;
  if (value instanceof Places) {
    if (value._scan) {
      __host.printScan(String(label || ""), value._scan.id, __jsonStringify(setMeta(value)));
      return;
    }
    __host.print(
      String(label || ""),
      __jsonStringify({
        kind: "places",
        items: [...value].map(serializePlace),
        ...setMeta(value),
      }),
    );
    return;
  }
  if (value && typeof value === "object" && "path" in value && "kind" in value) {
    __host.print(
      String(label || ""),
      __jsonStringify({
        kind: "places",
        items: [serializePlace(value)],
        how: String(value.name || ""),
        level: "auto",
        pad: 3,
        exact: true,
        part: false,
        misses: [],
        unresolved: 0,
      }),
    );
    return;
  }
  __host.print(
    String(label || ""),
    __jsonStringify({
      kind: "plain",
      text: formatPlain(value),
    }),
  );
}

function print(...values) {
  for (const x of values) __print("", x);
}

const console = __freeze({ log: print });

__freeze(ALIAS);
__freeze(METHODS);

globalThis.Places = Places;
globalThis.find = find;
globalThis.changed = changed;
globalThis.search = search;
globalThis.symbols = symbols;
globalThis.at = at;
globalThis.reaches = reaches;
globalThis.flowsInto = flowsInto;
globalThis.flowsBetween = flowsBetween;
globalThis.repo = repo;
globalThis.plan = plan;
globalThis.help = help;
globalThis.print = print;
globalThis.console = console;
__defineProperty(globalThis, "__print", {
  value: __print,
  writable: false,
  configurable: false,
  enumerable: false,
});
})
