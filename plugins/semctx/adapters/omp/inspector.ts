import * as path from "node:path";
import { pathToFileURL } from "node:url";
import { nativeConceptCue } from "./native-concepts";
import type { DescribeContext, NativeChild, NativeNode, NativeUiEvent, NativeView } from "./native-node";
import type { JSXNode } from "@oh-my-pi/pi-tui";
import type { NativeHost, NativeSurface } from "./native-host";
import { GraphInspector, readGraph, type GraphData, type GraphNavigation } from "./graph";
import { strengths } from "./graph-data/matches.js";
import { matchScoreIndicator, matchVerificationIcon } from "./match-indicators";
import { resultGraph } from "./result-graph";
import { anchor, anchorPosition } from "./source-location";
import { readWarnings } from "./partial-answers";
import { acceptConceptOverview, conceptRevision, lookupConcept, subscribeConcepts } from "./concept-colors";
import { nativeElement, supportsElements } from "./native-elements";
import type { GraphAppearance } from "./graph-appearance";
import { boundedTooltip, compactTooltip } from "./tooltip-text";

/** Catalog sizes in binary units, matching the CLI status text. */
function byteSize(bytes: number): string {
	const units = ["bytes", "KiB", "MiB", "GiB", "TiB"];
	let value = bytes, unit = 0;
	while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++; }
	return unit === 0 ? `${bytes} ${bytes === 1 ? "byte" : "bytes"}` : `${value.toFixed(1)} ${units[unit]}`;
}

const MAX_BYTES = 32 * 1024;
const MAX_HITS = 32;
const COMPACT_MATCHES = 6;
const OPERATIONS: Record<string, Display["kind"]> = {
	search_codebase: "search", read_source: "source", batch_lookup: "batch", sync_status: "status",
	find_definition: "batch", find_references: "batch", who_calls: "batch", implementations_of: "batch",
	search_symbols: "batch", expand_chunk: "batch", symbol_at_position: "batch",
	trace: "graph", call_graph: "graph", call_path: "graph", reaches: "graph", flows_into: "graph",
	flows_between: "graph", type_hierarchy: "graph", cycles: "graph", duplicates: "graph", unused: "graph",
	imports: "graph", symbol_edges: "graph", external_links: "graph", list_projects: "graph", file_outline: "graph",
	overview: "graph",
};
// Raw, unsanitized MCP identities, not a prefix-based ownership test.
// Claude/agent-plugin discovery namespaces `${plugin}:${server}`; native OMP packages keep the raw server name.
const SERVERS = new Set(["semctx", "semctx:semctx"]);

type Obj = Record<string, unknown>;
interface Identity { codebaseId: string | null; name: string | null; localRoot: string | null; copy: "checkout" | "canonical" }

/** 1-based line, character column, and UTF-16 column; 0-based UTF-8 byte. */
export interface SourcePosition { line: number; column: number; columnUtf16: number; byte: number }
/** An exact extent. `end` is exclusive. */
export interface SourceRange { start: SourcePosition; end: SourcePosition }
/** The inclusive lines and the bytes of a chunk, which has no columns. */
export interface ChunkSpan { lineStart: number; lineEnd: number; byteStart: number; byteEnd: number }
export interface Hit {
	path: string | null; symbol: string | null; qualifiedName: string | null; language: string | null; kind: string | null;
	score: number | null; range: SourceRange | null; nameRange: SourceRange | null; chunk: ChunkSpan | null;
	snippet: string | null; snippetStartLine: number | null; snippetEndLine: number | null;
	snippetStartByte: number | null; snippetEndByte: number | null;
	enclosingSymbol?: string | null; isWrite?: boolean | null; referenceNamespace?: string | null;
	referenceKind?: string | null; externalTarget?: string | null; project?: string | null;
	expanded?: boolean | null; expansionReason?: string | null;
	codebaseId: string | null; binding: { state: "bound" | "changed-local" | "range-mismatch" | "unverified" | "not-probed"; reason: string | null };
}
const ROW_CAPABILITIES = ["meter", "el", "icon", "kv", "section", "code"] as const;
interface Search { kind: "search"; query: string; hits: Hit[]; indexWarning: string | null; budgetNote?: string | null }
interface Source {
	kind: "source"; path: string; text: string; language: string | null; sourceOrigin: string;
	contentHash: string; encoding: string; binary: boolean; truncated: boolean;
	byteStart: number; byteEnd: number; fileSize: number; lineStart: number | null; lineEnd: number | null;
}
interface Batch { kind: "batch"; symbols: { symbol: string; hits: Hit[] }[] }
interface Status {
	kind: "status"; coordinator: Obj | null; catalog: { files: number; bytes: number } | null;
	catalogError: string | null; jobId: string | null; job: Obj | null; jobError: string | null;
}
export type Display = { version: 1; identity: Identity } & (Search | Source | Batch | Status | GraphData);
const object = (v: unknown): v is Obj => v !== null && typeof v === "object" && !Array.isArray(v);
const nullableString = (v: unknown): v is string | null => v === null || typeof v === "string";
const integer = (v: unknown): v is number => typeof v === "number" && Number.isSafeInteger(v);
const coordinate = (v: unknown, min: number) => v === null || (integer(v) && v >= min);
const nullableRange = (a: unknown, b: unknown, min: number) => coordinate(a, min) && coordinate(b, min) && (a === null || b === null || (a as number) <= (b as number));

/** Bound traversal before serialization, including malformed/deep/cyclic host values. */
function bounded(value: unknown, localOverview = false): boolean {
	const maxBytes = localOverview ? 3 * 1024 * 1024 : MAX_BYTES, maxNodes = localOverview ? 400_000 : 4096;
	const stack: { value: unknown; depth: number }[] = [{ value, depth: 0 }];
	const seen = new Set<object>();
	let nodes = 0, chars = 0;
	while (stack.length > 0) {
		const entry = stack.pop()!;
		if (++nodes > maxNodes || entry.depth > 16) return false;
		const v = entry.value;
		if (typeof v === "string") chars += v.length;
		else if (v !== null && typeof v === "object") {
			if (seen.has(v)) return false;
			seen.add(v);
			for (const [key, child] of Object.entries(v)) {
				chars += key.length;
				stack.push({ value: child, depth: entry.depth + 1 });
				if (stack.length > maxNodes) return false;
			}
		} else if (v !== null && typeof v !== "number" && typeof v !== "boolean") return false;
		if (chars > maxBytes) return false;
	}
	return Buffer.byteLength(JSON.stringify(value), "utf8") <= maxBytes;
}
const position = (v: unknown): v is SourcePosition => object(v) && [v.line, v.column, v.columnUtf16].every(n => integer(n) && n >= 1) && integer(v.byte) && v.byte >= 0;
const sourceRange = (v: unknown) => v === null || (object(v) && position(v.start) && position(v.end) && v.start.byte <= v.end.byte);
const chunkSpan = (v: unknown) => v === null || (object(v) && [v.lineStart, v.lineEnd].every(n => integer(n) && n >= 1) &&
	[v.byteStart, v.byteEnd].every(n => integer(n) && n >= 0) && (v.lineStart as number) <= (v.lineEnd as number) && (v.byteStart as number) <= (v.byteEnd as number));
function hit(v: unknown): v is Hit {
	if (!object(v) || !["path", "symbol", "qualifiedName", "language", "kind", "snippet", "codebaseId"].every(k => nullableString(v[k]))) return false;
	if (!(v.score === null || (typeof v.score === "number" && Number.isFinite(v.score)))) return false;
	if (!["enclosingSymbol", "referenceNamespace", "referenceKind", "externalTarget", "project", "expansionReason"].every(k => v[k] === undefined || nullableString(v[k])) ||
		![v.isWrite, v.expanded].every(flag => flag === undefined || flag === null || typeof flag === "boolean")) return false;
	if (!sourceRange(v.range) || !sourceRange(v.nameRange) || !chunkSpan(v.chunk) ||
		!nullableRange(v.snippetStartLine, v.snippetEndLine, 0) || !nullableRange(v.snippetStartByte, v.snippetEndByte, 0)) return false;
	return object(v.binding) && ["bound", "changed-local", "range-mismatch", "unverified", "not-probed"].includes(String(v.binding.state)) && nullableString(v.binding.reason);
}
function hits(v: unknown): v is Hit[] { return Array.isArray(v) && v.length <= MAX_HITS && v.every(hit); }

/** Consume only the typed, out-of-model carrier. Never parse transcript text. */
export function readDisplay(value: unknown, operation: string, localOverview = false): Display | undefined {
	try {
		const fullOverview = localOverview && operation === "overview";
		if ((operation === "overview" && !fullOverview) || !bounded(value, fullOverview) || !object(value) || value.version !== 1 || value.kind !== OPERATIONS[operation]) return undefined;
		const id = value.identity;
		if (!object(id) || !["codebaseId", "name", "localRoot"].every(k => nullableString(id[k])) || !["checkout", "canonical"].includes(String(id.copy))) return undefined;
		if (id.copy === "canonical" && id.localRoot !== null) return undefined;
		switch (value.kind) {
			case "search":
				if (typeof value.query !== "string" || !hits(value.hits) || !nullableString(value.indexWarning) ||
					!(value.budgetNote === undefined || nullableString(value.budgetNote))) return undefined;
				break;
			case "graph": if (!readGraph(value, hit, fullOverview)) return undefined; break;
			case "batch": {
				if (!Array.isArray(value.symbols)) return undefined;
				let count = 0;
				for (const s of value.symbols) {
					if (!object(s) || typeof s.symbol !== "string" || !hits(s.hits)) return undefined;
					count += s.hits.length;
				}
				if (count > MAX_HITS) return undefined;
				break;
			}
			case "source":
				if (!["path", "text", "sourceOrigin", "contentHash", "encoding"].every(k => typeof value[k] === "string") ||
					!nullableString(value.language) || !["content-plane", "verified-local"].includes(String(value.sourceOrigin)) ||
					typeof value.binary !== "boolean" || typeof value.truncated !== "boolean" ||
					![value.byteStart, value.byteEnd, value.fileSize].every(v => integer(v) && v >= 0) ||
					(value.byteStart as number) > (value.byteEnd as number) || (value.byteEnd as number) > (value.fileSize as number) ||
					!nullableRange(value.lineStart, value.lineEnd, 0)) return undefined;
				break;
			case "status":
				if (!(value.coordinator === null || object(value.coordinator)) || !(value.job === null || object(value.job)) ||
					!["catalogError", "jobId", "jobError"].every(k => nullableString(value[k])) ||
					!(value.catalog === null || (object(value.catalog) && integer(value.catalog.files) && value.catalog.files >= 0 && integer(value.catalog.bytes)))) return undefined;
				if (object(value.job) && (!integer(value.job.filesEmbedded) || !integer(value.job.filesFailed) ||
					!["error", "startedAt", "completedAt"].every(k => nullableString((value.job as Obj)[k])) ||
					!["filesToEmbed", "filesToDelete", "filesDeleted", "chunkCount"].every(k => value.job && ((value.job as Obj)[k] === undefined || integer((value.job as Obj)[k]))))) return undefined;
				break;
			default: return undefined;
		}
		if (fullOverview) acceptConceptOverview(value as unknown as Display);
		return value as unknown as Display;
	} catch { return undefined; }
}

const clean = (s: string) => s.replace(/[\x00-\x08\x0b-\x1f\x7f-\x9f]/g, "");
const label = (s: string) => clean(s).replace(/[\r\n\t]/g, " ");
const text = (s: string, p: Record<string, unknown> = {}): Extract<NativeNode, { k: "text" }> => ({
	k: "text",
	p: { ...(typeof p.tone === "string" ? { spans: [{ t: label(s), s: p.tone }] } : { text: label(s) }), ...p },
});

function lineCount(s: string): number { return s.length === 0 ? 0 : s.split("\n").length - (s.endsWith("\n") ? 1 : 0); }
/** Marks describe the returned snippet, never a verified jump into the current checkout. */
export function snippetWindow(h: Hit): { start: number; end: number; focus?: number; mark?: readonly [number, number] } | undefined {
	if (h.snippet === null || h.snippetStartLine === null || h.snippetStartLine < 1 || h.snippetEndLine === null ||
		lineCount(h.snippet) !== h.snippetEndLine - h.snippetStartLine + 1) return undefined;
	const at = anchorPosition(h);
	const focus = at && at.line >= h.snippetStartLine && at.line <= h.snippetEndLine &&
		(h.snippetStartByte === null || h.snippetEndByte === null ||
			(at.byte >= h.snippetStartByte && at.byte < h.snippetEndByte)) ? at.line : undefined;
	const range = !at && h.chunk ? [Math.max(h.chunk.lineStart, h.snippetStartLine), Math.min(h.chunk.lineEnd, h.snippetEndLine)] as const : undefined;
	return { start: h.snippetStartLine, end: h.snippetEndLine, focus,
		mark: focus !== undefined ? [focus, focus] : range && range[0] <= range[1] ? range : undefined };
}
const UNVERIFIED_FILE_LINK = "Open current checkout file · indexed location unverified";
function sourceLink(id: Identity, h: Hit): string | undefined {
	if (id.copy !== "checkout" || id.localRoot === null || !path.isAbsolute(id.localRoot) || !h.path ||
		!id.codebaseId || h.codebaseId !== id.codebaseId || path.isAbsolute(h.path) || /^[a-z][a-z0-9+.-]*:/i.test(h.path)) return undefined;
	const root = path.resolve(id.localRoot), file = path.resolve(root, h.path);
	const rel = path.relative(root, file);
	if (!rel || rel === ".." || rel.startsWith(`..${path.sep}`) || path.isAbsolute(rel)) return undefined;
	return pathToFileURL(file).href;
}

function location(h: Hit): string { return `${h.path ?? "Path unavailable"}${anchor(h)}`; }

export class SemctlInspector implements NativeView {
	private readonly expandedHits = new Set<number>();
	private readonly expandedSections = new Set<string>();
	private readonly graph?: GraphInspector;
	private readonly supplementaryGraph: boolean;
	private comparisonHits?: readonly Hit[];
	private readonly hits: Hit[];
	private readonly resultRowCount: number;
	private readonly compactHitCount: number;
	private showAllRows = false;
	private selectedHit = -1;
	private selectionRevision = 0;
	private rowsCache: { mask: number; dark: boolean; revision: number; comparison: readonly Hit[]; nodes: NativeNode[] } | undefined;
	private static repaintConcepts(owner: SemctlInspector): void { owner.requestRender(); }
	constructor(
		readonly display: Display,
		private readonly requestRender: () => void,
		private readonly fallbackBody: () => readonly NativeChild[] = () => [],
		private readonly fallbackText = "",
		graphSummary: "header" | "body" = "body",
		private readonly presentation: "inline" | "overview" = "inline",
		private readonly expandedResult: () => boolean = () => false,
	) {
		this.hits = display.kind === "search" ? display.hits : display.kind === "batch" ? display.symbols.flatMap(group => group.hits) :
			display.kind === "graph" ? display.nodes.flatMap(node => node.hit ? [node.hit] : []) : [];
		this.resultRowCount = this.hits.length;
		this.compactHitCount = Math.min(this.hits.length, COMPACT_MATCHES);
		if (presentation === "overview" && display.kind === "batch") {
			let rows = 0, compactHits = 0;
			for (const group of display.symbols) {
				compactHits += Math.max(0, Math.min(group.hits.length, COMPACT_MATCHES - rows));
				rows += Math.max(1, group.hits.length);
			}
			this.resultRowCount = rows;
			this.compactHitCount = compactHits;
		}
		subscribeConcepts(this, SemctlInspector.repaintConcepts);
		const graph = display.kind === "graph" ? display : resultGraph(display);
		this.supplementaryGraph = display.kind !== "graph" && graph !== undefined;
		if (graph) this.graph = new GraphInspector(graph, requestRender, hit => {
			const preview = new SemctlInspector({ version: 1, identity: display.identity, kind: "search",
				query: "", hits: [hit], indexWarning: null }, requestRender, undefined, undefined, "body", presentation, this.expandedResult);
			// A graph selection is still ranked against its original result, not a one-hit query.
			preview.comparisonHits = this.hits;
			preview.expandedHits.add(0);
			return preview;
		}, display.identity.codebaseId, this.hits, this.supplementaryGraph ? "body" : graphSummary, presentation);
	}
	move(delta: number): void { this.graph?.move(delta); }
	setActivity(targets: readonly string[]): void { this.graph?.setActivity(targets); }
	setAppearance(appearance: Readonly<GraphAppearance>): void { this.graph?.setAppearance(appearance); }
	navigation(): GraphNavigation | undefined { return this.graph?.navigation(); }
	restoreNavigation(state: GraphNavigation): void { this.graph?.restoreNavigation(state); }
	private get standalone(): boolean { return this.presentation === "overview"; }
	private get allRows(): boolean { return this.standalone ? this.showAllRows : this.expandedResult(); }
	private get visibleHitCount(): number { return this.allRows ? this.hits.length : this.compactHitCount; }
	private toggleResultRows(): boolean {
		if (!this.standalone || this.resultRowCount <= COMPACT_MATCHES || (this.display.kind !== "batch" && this.display.kind !== "search")) return false;
		this.showAllRows = !this.showAllRows;
		if (this.selectedHit >= this.visibleHitCount) {
			this.selectedHit = -1;
			this.rowsCache = undefined;
		}
		this.requestRender();
		return true;
	}
	private toggleHit(index: number): void {
		if (this.expandedHits.has(index)) this.expandedHits.delete(index);
		else this.expandedHits.add(index);
		if (this.standalone) this.selectedHit = index;
		this.rowsCache = undefined;
		this.requestRender();
	}
	/** The page maps host key bindings to these result actions. */
	handlePageKey(key: "up" | "down" | "confirm" | "expand"): boolean {
		if (!this.standalone) return false;
		if (key === "expand") return this.toggleResultRows();
		if (this.display.kind === "graph") {
			if (key === "confirm" || this.display.nodes.length === 0) return false;
			this.move(key === "up" ? -1 : 1);
			return true;
		}
		if ((this.display.kind !== "search" && this.display.kind !== "batch") || !this.visibleHitCount) return false;
		if (key === "confirm") this.toggleHit(Math.max(0, this.selectedHit));
		else {
			const next = this.selectedHit < 0 ? 0 : this.selectedHit + (key === "up" ? -1 : 1);
			this.selectedHit = Math.max(0, Math.min(this.visibleHitCount - 1, next));
			this.selectionRevision++;
			this.rowsCache = undefined;
			this.requestRender();
		}
		return true;
	}
	handleNativeEvent(event: NativeUiEvent): void {
		if (event.type === "toggle" && event.key !== "") {
			const key = event.key.slice(event.key.lastIndexOf("/") + 1);
			if (event.collapsed) this.expandedSections.delete(key);
			else this.expandedSections.add(key);
		} else if (event.type === "action" && event.act === "result-rows") {
			this.toggleResultRows();
			return;
		} else if (event.type === "action" && event.act === "graph") {
			if (this.expandedSections.has("graph")) this.expandedSections.delete("graph");
			else this.expandedSections.add("graph");
		} else if (event.type === "action" && event.act.startsWith("hit:")) {
			const n = Number(event.act.slice(4));
			if ((this.display.kind === "search" || this.display.kind === "batch") && Number.isSafeInteger(n) &&
				n >= 0 && n < (this.standalone ? this.visibleHitCount : this.hits.length)) this.toggleHit(n);
			return;
		} else return;
		this.rowsCache = undefined;
		this.requestRender();
	}
	private section(key: string, head: string, children: NativeNode[], cx: DescribeContext): NativeNode[] {
		if (!cx.supports("section")) return children;
		return [{ k: "section", key, p: { head, collapsible: true, collapsed: !this.expandedSections.has(key) }, c: children }];
	}
	private preview(h: Hit, cx: DescribeContext): NativeNode[] {
		const w = snippetWindow(h);
		const out: NativeNode[] = [];
		if (typeof h.expanded === "boolean") {
			const scope = h.expanded ? "Expanded symbol" : `Chunk only${h.expansionReason ? ` · ${label(h.expansionReason)}` : ""}`;
			out.push(text(scope, { tone: h.expanded ? "muted" : "warning" }));
		}
		if (h.snippet) out.push(...this.sourceNodes(h.snippet, { path: h.path ?? undefined, language: h.language ?? undefined,
			start: w?.start, focus: w?.focus ?? w?.mark?.[0], mark: w?.mark,
			limit: this.standalone || this.expandedResult() ? undefined : 12 }, cx));
		else out.push(text("No source preview in this result.", { tone: "muted" }));
		return out;
	}
	private matchDetails(d: Display, h: Hit, index: number, cx: DescribeContext): NativeNode[] {
		const items = [
			{ k: "Location", v: location(h) },
			{ k: "Symbol", v: h.qualifiedName ?? h.symbol ?? "Unavailable" },
		];
		if (h.enclosingSymbol) items.push({ k: "Enclosing symbol", v: h.enclosingSymbol });
		if (typeof h.isWrite === "boolean") items.push({ k: "Access", v: h.isWrite ? "write" : "read" });
		if (h.referenceNamespace) items.push({ k: "Namespace", v: h.referenceNamespace });
		if (h.referenceKind) items.push({ k: "Reference kind", v: h.referenceKind });
		if (h.externalTarget) items.push({ k: "External target", v: h.externalTarget });
		if (h.project) items.push({ k: "Project", v: h.project });
		items.push({ k: "Query codebase", v: `${d.identity.codebaseId ?? "Unknown"} · ${d.identity.copy}` });
		if (h.codebaseId && h.codebaseId !== d.identity.codebaseId) items.push({ k: "Hit codebase", v: h.codebaseId });
		if (d.identity.localRoot) items.push({ k: "Checkout", v: d.identity.localRoot });
		const details: NativeNode[] = cx.supports("kv")
			? [{ k: "kv", p: { items: items.map(item => ({ k: item.k, v: clean(item.v) })) } }]
			: items.map(item => text(`${item.k}: ${item.v}`));
		return this.section(`match-details-${index}`, "Details", details, cx);
	}
	private sourceNodes(source: string, info: { path?: string; language?: string; start?: number; focus?: number; mark?: readonly [number, number]; limit?: number }, cx: DescribeContext): NativeNode[] {
		const lines = info.limit === undefined ? undefined : source.match(/[^\n]*\n|[^\n]+$/g) ?? [];
		const total = lines?.length ?? lineCount(source);
		const count = Math.min(info.limit ?? total, total);
		const focusIndex = info.start !== undefined && info.focus !== undefined ? info.focus - info.start : 0;
		const offset = Math.max(0, Math.min(total - count, focusIndex - Math.floor(count / 2)));
		// A final line terminator is not another source line. Preserve intentional blank lines.
		const shown = (lines && count < total ? lines.slice(offset, offset + count).join("") : source).replace(/\r?\n$/, "");
		const start = info.start !== undefined ? info.start + offset : undefined;
		const marks: { line: number; tone: "accent" }[] = [];
		if (start !== undefined && info.mark) {
			const end = Math.min(info.mark[1], start + count - 1);
			for (let line = Math.max(start, info.mark[0]); line <= end; line++) marks.push({ line, tone: "accent" });
		}
		const result: NativeNode[] = [cx.supports("code") ? {
			k: "code", key: "source", p: { text: clean(shown), path: info.path, lang: info.language, start,
				numbers: start !== undefined, wrap: this.standalone, marks: marks.length ? marks : undefined },
		} : { k: "text", p: { text: clean(shown), wrap: this.standalone ? "word" : "none" } }];
		if (count < total) result.push(text(`Showing ${count} of ${total} lines · expand this result to read all`, { tone: "muted" }));
		return result;
	}
	private hitRows(d: Display, rows: Hit[], cx: DescribeContext): NativeNode[] {
		const compared = this.comparisonHits ?? rows;
		let mask = (Number(cx.feature("styles")) << ROW_CAPABILITIES.length) |
			(Number(cx.reduceMotion) << (ROW_CAPABILITIES.length + 1)) | (Number(this.allRows) << (ROW_CAPABILITIES.length + 2));
		for (const [index, kind] of ROW_CAPABILITIES.entries()) if (kind === "el" ? supportsElements(cx) : cx.supports(kind)) mask |= 1 << index;
		const revision = conceptRevision(), cached = this.rowsCache;
		if (cached && cached.mask === mask && cached.dark === cx.dark && cached.revision === revision && cached.comparison === compared) return cached.nodes;
		const scales = strengths(compared);
		const result = rows.map((h, i): NativeNode => {
			const expanded = this.expandedHits.has(i);
			const selected = this.standalone && this.selectedHit === i;
			const rank = this.comparisonHits ? compared.indexOf(h) : i;
			const strength = scales[rank];
			const indicator = matchScoreIndicator(h, rank, strength ?? null, cx, `hit:${i}`);
			const tip = compactTooltip(h.qualifiedName ?? h.symbol ?? h.kind ?? "Symbol unavailable", h.enclosingSymbol && `In ${h.enclosingSymbol}`,
				`${expanded ? "Collapse" : "Expand"} source`);
			const file = label(h.path ?? "Path unavailable");
			const symbol = h.symbol ?? h.qualifiedName ?? h.kind ?? "—";
			const concept = lookupConcept(h.codebaseId ?? d.identity.codebaseId, h.path);
			const cue = concept && nativeConceptCue(concept, cx, expanded);
			const context = h.enclosingSymbol ? `${symbol} in ${h.enclosingSymbol}` : symbol;
			const cut = Math.max(file.lastIndexOf("/"), file.lastIndexOf("\\")) + 1, href = sourceLink(d.identity, h);
			const filename: NativeNode = { k: "text", p: { role: "semctl.match.path", spans: [
				{ t: file.slice(0, cut), s: "dim" },
				{ t: file.slice(cut), s: "strong", ...(href ? { href } : {}) },
				{ t: label(location(h).slice((h.path ?? "Path unavailable").length)), s: "muted" },
			], shrink: 1, min: { w: 0 }, wrap: "none", truncate: "middle",
				title: compactTooltip(location(h), href && (h.binding.state === "bound" ? "Open checkout file" : UNVERIFIED_FILE_LINK)) } };
			const chip: NativeNode = { k: "row", key: `hit-${i}`,
				reveal: selected && this.selectionRevision > 0 ? { at: "nearest", n: this.selectionRevision } : undefined,
				p: { role: "omp.tool.chip", gap: "xs", align: "center", wrap: false, mark: expanded || selected ? "pick" : undefined, max: { w: 1 }, actions: { click: `hit:${i}` }, title: tip, aria: `${expanded ? "Collapse" : "Expand"} match ${i + 1}: ${location(h)}. ${label(context)}` }, c: [
				cue ? nativeElement({ ...cue, k: "el", p: { ...cue.p, actions: { click: `hit:${i}` } } }) : text(expanded ? "▾" : "▸", { tone: "muted", wrap: "none", shrink: 0 }),
				...(cx.supports("icon") ? [{ k: "icon" as const, key: "file-icon", p: { name: "file", shrink: 0, aria: file } }] : []),
				filename,
				...(indicator ? [indicator] : []),
				matchVerificationIcon(h, cx, `hit:${i}`),
			] };
			return { k: "col", key: `match-${i}`, p: { role: expanded ? "semctl.match.expanded" : "semctl.match",
				basis: expanded ? undefined : "content", grow: 0, shrink: 1, min: { w: 0 }, max: { w: 1 },
				hidden: i >= this.visibleHitCount }, c: [
				chip,
				...(expanded ? [{ k: "col" as const, key: "preview", p: { role: "semctl.match.preview", gap: "xs" as const }, c: [
					text(context, { tone: "muted", wrap: "none", truncate: "end", title: compactTooltip(
						h.qualifiedName ?? h.symbol, h.enclosingSymbol && `In ${h.enclosingSymbol}`, h.project && `Project: ${h.project}`) }),
					...this.preview(h, cx), ...this.matchDetails(d, h, i, cx),
				] }] : []),
			] };
		});
		this.rowsCache = { mask, dark: cx.dark, revision, comparison: compared, nodes: result };
		return result;
	}
	describe(cx: DescribeContext): NativeNode | null {
		if (!(["col", "row", "text"] as const).every(k => cx.supports(k))) {
			const source = this.returnedSource();
			return { k: "col", c: [...this.fallbackBody(), ...(source ? [{ k: "text" as const, p: { text: source, wrap: "word" as const } }] : [])] };
		}
		const d = this.display;
		if (d.kind === "graph") return { k: "col", p: { gap: "sm" }, c: [this.graph!] };
		const children: NativeNode[] = [];
		const styled = supportsElements(cx) && cx.feature("styles");
		if (d.kind === "search" || d.kind === "batch") {
			const rows = this.hits;
			const rendered = this.hitRows(d, rows, cx);
			if (d.kind === "search" && d.budgetNote) children.push(text(d.budgetNote, { role: "semctl.search.limit", tone: "warning", wrap: "word" }));
			if (d.kind === "search" && rows.length === 0) {
				children.push(text(d.budgetNote ? "No matches returned" : "No matches"));
				if (!d.budgetNote) children.push(text("Try a symbol name or a shorter description.", { tone: "muted" }));
			}
			if (this.standalone && d.kind === "batch" && d.symbols.length === 0) children.push(text("No symbols returned."));
			const entries: NativeNode[] = [];
			// When no name matched, one summary line replaces a repeated status on every name. The names keep their rows for paging.
			const missed = d.kind === "batch" && d.symbols.length > 1 && d.symbols.every(s => s.hits.length === 0);
			if (missed) children.push(text(`No indexed matches for ${d.symbols.length} names`, { role: "semctl.batch.summary" }));
			if (d.kind === "batch") {
				let offset = 0, slot = 0;
				for (const [index, s] of d.symbols.entries()) {
					if (this.standalone || d.symbols.length > 1 || s.hits.length === 0) {
						const first = this.standalone ? slot : s.hits.length ? offset : index;
						const matches = missed ? "" : ` · ${s.hits.length === 0 ? "no match" : s.hits.length === 1 ? "1 match" : `${s.hits.length} matches`}`;
						entries.push({ ...text(`${s.symbol}${matches}`, {
							role: "semctl.batch.heading", basis: "100%", tone: "muted", wrap: "none", truncate: "end",
							hidden: !this.allRows && first >= COMPACT_MATCHES,
						}), key: `${s.hits.length ? "batch-group" : "batch-miss"}-${index}` });
					}
					entries.push(...rendered.slice(offset, offset + s.hits.length));
					offset += s.hits.length;
					slot += Math.max(1, s.hits.length);
				}
			} else entries.push(...rendered);
			const remaining = this.resultRowCount - COMPACT_MATCHES;
			if (this.standalone && remaining > 0) {
				const noun = d.kind === "search" ? "match" : "result", plural = d.kind === "search" ? "matches" : "results";
				const caption = this.showAllRows ? `Show fewer ${plural} (E)` : `Show ${remaining} more ${remaining === 1 ? noun : plural} (E)`;
				const props = { actions: { click: "result-rows" }, aria: caption };
				children.push(styled ? nativeElement({ k: "el", key: "result-rows", p: { tag: "button", ...props,
					attrs: { "aria-expanded": this.showAllRows } }, c: [text(caption)] })
					: { ...text(caption, { ...props, tone: "accent" }), key: "result-rows" });
			}
			if (this.supplementaryGraph) entries.push(this.graphControl(cx, styled));
			// Keep stable match nodes and selection across result expansion.
			// Styled hosts gate chip arrival and score easing on data-motion, which only an element carries.
			children.push(styled ? nativeElement({ k: "el", key: "matches", p: { tag: "div", role: "semctl.matches",
				attrs: { "data-motion": cx.reduceMotion ? "reduced" : "full" } }, c: entries })
				: { k: "row", key: "matches", p: { role: "semctl.matches", gap: "xs", wrap: true, align: "start" }, c: entries });
			if (this.supplementaryGraph && this.expandedSections.has("graph")) children.push({
				k: "col", key: "result-graph", p: { gap: "xs" }, c: [text("Matches by file", { tone: "muted" }), this.graph!],
			});
		} else if (d.kind === "source") {
			const header = text(`${d.path} · ${d.sourceOrigin} · bytes ${d.byteStart}–${d.byteEnd}/${d.fileSize}${d.truncated ? " · truncated" : ""}${d.binary ? " · binary" : ""}`, { title: compactTooltip(`Hash: ${d.contentHash}`, `Encoding: ${d.encoding}`) });
			const concept = lookupConcept(d.identity.codebaseId, d.path), cue = concept && nativeConceptCue(concept, cx);
			children.push(cue ? { k: "row", p: { gap: "sm", align: "center" }, c: [cue, header] } : header);
			const numbered = d.lineStart !== null && d.lineStart > 0 && d.lineEnd !== null && lineCount(d.text) === d.lineEnd - d.lineStart + 1;
			children.push(...this.sourceNodes(d.text, { path: d.path, language: d.language ?? undefined, start: numbered ? d.lineStart! : undefined,
				limit: this.standalone || this.expandedResult() ? undefined : 16 }, cx));
		} else children.push(...this.status(d, cx));
		return { k: "col", p: { gap: "sm" }, c: children };
	}
	/** The result graph toggle trails the match chips on their last line. */
	private graphControl(cx: DescribeContext, styled: boolean): NativeNode {
		const open = this.expandedSections.has("graph");
		const action = { role: "semctl.match.graph", actions: { click: "graph" }, title: compactTooltip(`${open ? "Hide" : "Show"} result graph`, "File membership, not calls or dependencies"),
			aria: open ? "Hide result graph" : "Show result graph", shrink: 0 };
		return styled
			? nativeElement({ k: "el", key: "graph-control", p: { tag: "button", class: "semctl-icon-action", ...action,
				attrs: { "aria-pressed": open, "aria-expanded": open } }, c: [cx.supports("icon") ? { k: "icon", p: { name: "diagram" } } : text("Graph")] })
			: cx.supports("icon") ? { k: "icon", key: "graph-control", p: { name: "diagram", ...action } }
				: { ...text("Graph", { ...action, tone: "accent" }), key: "graph-control" };
	}
	private status(d: Status, cx: DescribeContext): NativeNode[] {
		const out: NativeNode[] = [text("Index snapshot · not live progress", { tone: "muted" })];
		// Coordinator state and the job identity are plumbing; they stay in the snapshot details below.
		const count = (n: number, noun: string) => `${n} ${noun}${n === 1 ? "" : "s"}`;
		const facts: { k: string; v: string }[] = [];
		if (d.catalog) facts.push({ k: "Catalog", v: `${count(d.catalog.files, "file")} · ${byteSize(d.catalog.bytes)}` });
		if (d.job) {
			const j = d.job;
			const planned = typeof j.filesToEmbed === "number" ? ` · ${j.filesToEmbed} planned` : "";
			facts.push({ k: "Last job", v: `${count(j.filesEmbedded, "file")} embedded · ${j.filesFailed} failed${planned}` });
			const stage = typeof j.currentStage === "string" ? label(j.currentStage) : "";
			const rate = typeof j.operationsPerSecond === "number" && Number.isFinite(j.operationsPerSecond) && j.operationsPerSecond >= 0 ? `${j.operationsPerSecond} files/s` : "";
			if (stage || rate) facts.push({ k: "Stage", v: [stage, rate].filter(Boolean).join(" · ") });
		}
		if (facts.length) out.push(...(cx.supports("kv") ? [{ k: "kv" as const, key: "facts", p: { items: facts.map(fact => ({ k: fact.k, v: clean(fact.v) })) } }]
			: facts.map(fact => text(`${fact.k}: ${fact.v}`))));
		if (d.coordinator && typeof d.coordinator.last_error === "string") out.push(text(`Last indexing error: ${d.coordinator.last_error}`, { tone: "error" }));
		for (const e of [d.catalogError, d.jobError, d.job?.error]) if (typeof e === "string") out.push(text(e, { tone: "error" }));
		const details: NativeNode = cx.supports("code") ? { k: "code", p: { text: clean(JSON.stringify({ coordinator: d.coordinator, catalog: d.catalog, jobId: d.jobId, job: d.job }, null, 2)), lang: "json", numbers: false, preview: { lines: 12 } } } : text(JSON.stringify(d));
		if (cx.supports("section")) out.push({ k: "section", key: "snapshot", p: { head: "Snapshot details", collapsible: true, collapsed: !this.expandedSections.has("snapshot") }, c: [details] });
		else out.push(details);
		return out;
	}
	/** The plain page retains the CLI output and adds source absent from summaries such as batch lookup. */
	returnedSource(): string | undefined {
		if (!this.standalone) return undefined;
		if (this.display.kind === "source") return this.display.text ? clean(`Returned source · ${this.display.path}\n${this.display.text}`) : undefined;
		const sections: string[] = [];
		for (const h of this.hits) if (h.snippet) sections.push(`${location(h)} · ${label(h.qualifiedName ?? h.symbol ?? "Match")}\n${h.snippet.replace(/\r?\n$/, "")}`);
		return sections.length ? clean(`Returned source\n${sections.join("\n\n")}`) : undefined;
	}
	render(width: number): readonly string[] {
		return clean(this.fallbackText).split(/\r?\n/).map(line => line.slice(0, Math.max(0, Math.floor(width))));
	}
}

interface HeadBadge { text: string; tone: "muted" | "warning"; title: string }
/** The card facts carry the codebase identity, so the inspector body starts with its content. */
export function identityBadge(id: Display["identity"]): HeadBadge {
	const name = id.name ?? (id.localRoot !== null && path.isAbsolute(id.localRoot) ? path.basename(id.localRoot) || "checkout" : "Codebase");
	return { text: `${label(name)}${id.copy === "canonical" ? " · canonical" : ""}`, tone: "muted",
		title: compactTooltip(`Codebase: ${id.codebaseId ?? "unbound"}`, id.localRoot && `Checkout: ${id.localRoot}`, `Copy: ${id.copy}`) };
}
function headBadges(display: Display): HeadBadge[] {
	const badges = [identityBadge(display.identity)];
	if (display.kind === "search" && display.indexWarning) badges.push({ text: "index warning", tone: "warning", title: boundedTooltip([display.indexWarning], 4) });
	return badges;
}

/**
 * The body of one semctl MCP result card. OMP draws the card head from its generic tool presenter, so the result
 * count and the codebase identity lead the body.
 */
export class InspectorCard implements NativeView {
	constructor(readonly view: SemctlInspector, readonly warnings: readonly string[], readonly meta: readonly string[],
		readonly badges: readonly HeadBadge[]) {}
	describe(cx: DescribeContext): NativeNode {
		const badges = this.badges.map((badge): NativeNode => cx.supports("badge")
			? { k: "badge", p: { text: badge.text, tone: badge.tone, title: badge.title } }
			: text(badge.text, { tone: badge.tone, title: badge.title, wrap: "none" }));
		return { k: "col", p: { gap: "sm" }, c: [
			{ k: "row", key: "facts", p: { role: "semctl.card.facts", gap: "sm", align: "center", wrap: true }, c: [
				...this.meta.map(fact => text(fact, { tone: "muted", wrap: "none" })), ...badges,
			] },
			...this.warnings.map(warning => text(warning, { role: "semctl.partial-answer", tone: "warning", wrap: "word" })),
			this.view,
		] };
	}
	render(width: number): readonly string[] { return this.view.render(width); }
}

/** The MCP result shape that OMP passes to a tool's `renderResult` hook. */
export interface InspectorResult {
	readonly content: readonly { readonly type: string; readonly text?: string }[];
	readonly details?: unknown;
	readonly isError?: boolean;
}

/** One tool can render many retained cards. MCP details own each response's local UI state and its surface. */
export function createInspectorRenderer(server: string, operation: string) {
	return (host: Pick<NativeHost, "surface">) => {
		interface State { view?: SemctlInspector; surface: NativeSurface; expanded: boolean }
		const states = new WeakMap<object, State>();
		return {
			/** Card output, or `undefined` so that OMP draws its generic result. */
			renderResult(result: InspectorResult, options: { readonly expanded: boolean; readonly isPartial: boolean }): JSXNode | undefined {
				const details = result.details;
				if (result.isError || !object(details) || details.isError === true || details.serverName !== server ||
					details.mcpToolName !== operation || !object(details.mcpMeta) || options.isPartial) return undefined;
				const warnings = readWarnings(details.mcpMeta.semctlWarnings);
				const display = readDisplay(details.mcpMeta.semctlDisplay, operation);
				if (!display || !warnings) return undefined;
				let state = states.get(details);
				if (!state) { state = { surface: host.surface(), expanded: options.expanded }; states.set(details, state); }
				const current = state;
				current.expanded = options.expanded;
				if (current.view?.display !== display) {
					const raw = result.content.filter(block => block.type === "text").map(block => block.text ?? "").join("\n\n");
					current.view = new SemctlInspector(display, current.surface.requestRender,
						() => [{ k: "text", p: { text: clean(raw), wrap: "word" } }], raw, "header", "inline", () => current.expanded);
				}
				const count = display.kind === "search" ? display.hits.length :
					display.kind === "batch" ? display.symbols.reduce((sum, s) => sum + s.hits.length, 0) : undefined;
				// The graph badge already marks a partial graph; the facts say when relationships are missing rather than zero.
				const meta = display.kind === "graph" ? [`${display.nodes.length} nodes`, display.edges.length ? `${display.edges.length} links`
					: display.truncated || display.loading ? "relationships unavailable" : "0 links"] : count === undefined ? [] : [
						`${!options.expanded && count > COMPACT_MATCHES ? `${COMPACT_MATCHES} of ` : ""}${count} ${count === 1 ? "match" : "matches"}`,
					];
				return current.surface.render(new InspectorCard(current.view, warnings, meta, headBadges(display)));
			},
		};
	};
}

/** Match raw MCP identities. Similar names from other servers never acquire semctl rendering. */
export function supportsInspector(server: string, operation: string): boolean {
	return SERVERS.has(server) && Object.hasOwn(OPERATIONS, operation);
}
