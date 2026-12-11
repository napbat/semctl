import { afterEach, describe, expect, test } from "bun:test";
import * as path from "node:path";
import type { ExecOptions, ExecResult, ExtensionAPI, ExtensionContext } from "@oh-my-pi/pi-coding-agent";
import type { DescribeContext, NativeKey, NativeNode, NativeUiEvent, NativeView } from "./native-node";
import type { NativeHost } from "./native-host";
import { readDisplay, SemctlInspector, type Display, type Hit } from "./inspector";
import { readStatusUpdate } from "./status";
import { GRAPH_OPERATIONS, GraphRequest, createGraphOverview, graphArguments, type GraphOverviewDependencies } from "./overview";
import { GraphAppearanceStore } from "./graph-appearance";
import { conceptRevision, lookupConcept, resetConcepts } from "./concept-colors";
import { inferConcepts } from "./graph-data/concepts.js";
import type { DocSource } from "./graph-data/doc-concepts.js";
import { asNativeElement } from "./native-elements";

const cwd = path.resolve("graph-overview-checkout");
const native: DescribeContext = { dark: true, reduceMotion: false, supports: () => true, feature: () => false };
// The fake surface returns each view itself, so tests describe, render and send keys to the mounted view.
function fakeHost(requestRender: () => void = () => {}): NativeHost {
	return {
		surface: () => ({ requestRender, render: view => view as never, overlay: view => view as never, dispose() {} }),
		native: () => true,
		wrap: (text, width) => text.split("\n").flatMap(line => line.length ? line.match(new RegExp(`.{1,${width}}`, "g"))! : [""]),
	};
}
const key = (id: string, text?: string): NativeKey => ({ id, text, kind: "press", raw: text ?? id });
type Result = ExecResult;
const result = (stdout: string, extra: Partial<Result> = {}): Result => ({ stdout, stderr: "", code: 0, killed: false, ...extra });
interface Deferred<T> { promise: Promise<T>; resolve(value: T): void; reject(error: Error): void }
function deferred<T>(): Deferred<T> { return Promise.withResolvers<T>(); }
const deps: GraphOverviewDependencies = {
	host: fakeHost(),
	readDisplay: () => undefined,
	createInspector: () => ({ render: () => [] }),
};
function pendingExecutor() {
	const pending: { command: string; args: string[]; options: ExecOptions | undefined; response: Deferred<Result> }[] = [];
	const exec: ExtensionAPI["exec"] = (command, args, options) => {
		const response = deferred<Result>(); pending.push({ command, args, options, response }); return response.promise;
	};
	return { exec, pending };
}
function nodes(root: NativeNode): NativeNode[] {
	const all = [root];
	if (root.k === "section" && root.p?.collapsed) return all;
	for (const child of root.c ?? []) {
		if ("k" in child) all.push(...nodes(child));
		else if (child.describe) { const body = child.describe(native); if (body) all.push(...nodes(body)); }
	}
	return all;
}
function content(root: NativeNode): string {
	return nodes(root).map(n => n.k === "text" ? n.p?.text ?? "" : "").join("\n");
}
const projects = GRAPH_OPERATIONS.find(operation => operation.id === "projects")!;

describe("read-only graph requests", () => {
	test("executes shell-free CLI JSON with cwd, timeout and cancellation signal only on an explicit run", async () => {
		const host = pendingExecutor(); let changes = 0;
		const request = new GraphRequest(host.exec, deps, () => changes++);
		expect(host.pending).toHaveLength(0);
		const operation = GRAPH_OPERATIONS.find(op => op.id === "trace")!;
		const work = request.run(operation, ["name; not a shell command"], cwd, () => cwd);
		expect(request.state.loading).toBe(true);
		expect(host.pending[0].command).toBe("semctl");
		expect(host.pending[0].args).toEqual(["graph", "--json", "trace", "--", "name; not a shell command"]);
		expect(host.pending[0].options?.cwd).toBe(cwd);
		expect(host.pending[0].options?.timeout).toBe(60_000);
		host.pending[0].response.resolve(result(JSON.stringify({ text: "Original complete text", display: null })));
		await work;
		expect(request.state).toEqual({ loading: false, text: "Original complete text", display: undefined, error: undefined });
		expect(changes).toBe(2);
	});
	test("replacement aborts old request and an abort-ignoring late result cannot replace newer state", async () => {
		const host = pendingExecutor();
		const request = new GraphRequest(host.exec, deps, () => {});
		const first = request.run(projects, [], cwd, () => cwd);
		const second = request.run(projects, [], cwd, () => cwd);
		expect(host.pending[0].options?.signal?.aborted).toBe(true);
		host.pending[1].response.resolve(result(JSON.stringify({ text: "new", display: null })));
		await second;
		host.pending[0].response.resolve(result(JSON.stringify({ text: "old", display: null })));
		await first;
		expect(request.state.text).toBe("new");
		const third = request.run(projects, [], cwd, () => cwd);
		request.cancel();
		expect(host.pending[2].options?.signal?.aborted).toBe(true);
		host.pending[2].response.reject(new Error("late cancellation"));
		await third;
		expect(request.state.loading).toBe(false);
		expect(request.state.error).toBeUndefined();
	});
	test("cwd identity rejects stale data and unrelated checkout metadata", async () => {
		const host = pendingExecutor();
		let current = cwd;
		const request = new GraphRequest(host.exec, deps, () => {});
		const work = request.run(projects, [], cwd, () => current);
		current = path.resolve("another-checkout");
		host.pending[0].response.resolve(result(JSON.stringify({ text: "wrong cwd", display: null })));
		await work;
		expect(request.state.text).not.toBe("wrong cwd");
		const foreign: Display = { version: 1, kind: "batch", identity: { codebaseId: "foreign", name: null, copy: "checkout", localRoot: current }, symbols: [] };
		const scoped = new GraphRequest(async () => result(JSON.stringify({ text: "do not open", display: foreign })), { ...deps, readDisplay: () => foreign }, () => {});
		await scoped.run(projects, [], cwd, () => cwd);
		expect(scoped.state.error).toContain("different checkout");
		expect(scoped.state.display).toBeUndefined();
	});
	test("preserves complete original text when preview is missing or invalid and surfaces CLI stderr", async () => {
		for (const display of [null, { malformed: true }]) {
			const request = new GraphRequest(async () => result(JSON.stringify({ text: "Full result\nwith caveats and all omitted nodes", display }), { stderr: "server warning" }), deps, () => {});
			await request.run(projects, [], cwd, () => cwd);
			expect(request.state.text).toBe("Full result\nwith caveats and all omitted nodes");
			expect(request.state.error).toContain("server warning");
			if (display) expect(request.state.error).toContain("showing original result");
		}
	});
	test("does not turn execution/JSON failures into empty successful graphs; refresh clears an error", async () => {
		const cases = [
			result("original stdout diagnostic", { code: 2, stderr: "not authenticated" }),
			result("not JSON"), result(JSON.stringify({ wrong: "shape" })), result("", { killed: true, code: -1 }),
		];
		for (const failure of cases) {
			const request = new GraphRequest(async () => failure, deps, () => {});
			await request.run(projects, [], cwd, () => cwd);
			expect(request.state.loading).toBe(false);
			expect(request.state.error).toBeTruthy();
			expect(request.state.display).toBeUndefined();
		}
		let failed = true;
		const request = new GraphRequest(async () => { if (failed) throw new Error("spawn failed"); return result(JSON.stringify({ text: "recovered" })); }, deps, () => {});
		await request.run(projects, [], cwd, () => cwd);
		expect(request.state.error).toBe("spawn failed");
		failed = false;
		await request.run(projects, [], cwd, () => cwd);
		expect(request.state.error).toBeUndefined();
		expect(request.state.text).toBe("recovered");
	});
	test("retains the same graph through refresh failure but never reuses it for another request", async () => {
		const host = pendingExecutor(), overview = GRAPH_OPERATIONS[0];
		const request = new GraphRequest(host.exec, { ...deps, readDisplay }, () => {});
		const initial = request.run(overview, [], cwd, () => cwd);
		host.pending[0].response.resolve(result(JSON.stringify({ text: "Available structure", display: indexedOverview(2) })));
		await initial;
		const display = request.state.display;
		expect(display?.kind).toBe("graph");
		const opened = new GraphRequest(host.exec, { ...deps, readDisplay }, () => {}, request);
		const refresh = opened.run(overview, [], cwd, () => cwd);
		expect(opened.state.display).toBe(display);
		host.pending[1].response.resolve(result("", { code: 1, stderr: "Graph layer is loading" }));
		await refresh;
		expect(opened.state.display).toBe(display);
		expect(opened.state.text).toBe("Available structure");
		expect(opened.state.error).toContain("Graph layer is loading");
		const different = opened.run(projects, [], cwd, () => cwd);
		expect(opened.state.display).toBeUndefined();
		host.pending[2].response.resolve(result("", { code: 1, stderr: "Project graph unavailable" }));
		await different;
		expect(opened.state.display).toBeUndefined();
	});
	test("retained request caches never cross symbol arguments or checkout identities", async () => {
		const host = pendingExecutor(), trace = GRAPH_OPERATIONS.find(operation => operation.id === "trace")!;
		const request = new GraphRequest(host.exec, { ...deps, readDisplay }, () => {});
		const first = request.run(trace, ["First"], cwd, () => cwd);
		host.pending[0].response.resolve(result(JSON.stringify({ text: "First symbol graph", display: indexedOverview(2) })));
		await first;
		expect(request.state.display).toBeDefined();
		const cached = new GraphRequest(host.exec, { ...deps, readDisplay }, () => {}, request);
		const changedArgument = cached.run(trace, ["Second"], cwd, () => cwd);
		expect(cached.state.display).toBeUndefined();
		host.pending[1].response.resolve(result("", { code: 1, stderr: "Second symbol unavailable" }));
		await changedArgument;
		expect(cached.state.display).toBeUndefined();
		expect(cached.state.text).not.toContain("First symbol graph");
		const otherRoot = path.resolve("isolated-graph-checkout");
		const changedRoot = request.run(trace, ["First"], otherRoot, () => otherRoot);
		expect(request.state.display).toBeUndefined();
		host.pending[2].response.resolve(result("", { code: 1, stderr: "Other checkout unavailable" }));
		await changedRoot;
		expect(request.state.display).toBeUndefined();
		expect(request.state.text).not.toContain("First symbol graph");
	});
	test("equivalent graph output retains the display while result text and diagnostics change", async () => {
		const host = pendingExecutor(), overview = GRAPH_OPERATIONS[0];
		let reads = 0;
		const request = new GraphRequest(host.exec, { ...deps, readDocSources: async () => [],
			readDisplay: (value, operation, local) => { reads++; return readDisplay(value, operation, local); } }, () => {});
		const run = async (stdout: string, stderr = "") => {
			const pending = request.run(overview, [], cwd, () => cwd);
			host.pending.at(-1)!.response.resolve(result(stdout, { stderr }));
			await pending;
		};
		const graph = indexedOverview(2);
		const same = JSON.stringify({ text: "Map", display: graph });
		await run(same);
		const display = request.state.display;
		expect(display).toBeDefined(); expect(request.unchanged).toBe(false);
		await run(same);
		expect(request.state.display).toBe(display); expect(request.state.text).toBe("Map");
		expect(request.unchanged).toBe(true); expect(reads).toBe(1);
		const { nodes: files, ...rest } = graph;
		const warnings = ["the graph answer is partial (project imports are incomplete)"];
		const wrapped = JSON.stringify({ warnings, display: { nodes: files, ...rest }, text: "Fresh result text" }, null, 2);
		const echo = `warning: ${warnings[0]}\n`;
		await run(wrapped, `separate CLI diagnostic\n${echo}`);
		expect(request.state.display).toBe(display);
		expect(request.state).toMatchObject({ text: "Fresh result text", error: "separate CLI diagnostic", warnings });
		expect(request.unchanged).toBe(true); expect(reads).toBe(1);
		await run(wrapped, echo);
		expect(request.state.display).toBe(display);
		expect(request.state.warnings).toEqual(warnings);
		expect(request.state.error).toBeUndefined();
		await run(JSON.stringify({ text: "Map", display: indexedOverview(3) }));
		expect(request.state.display).not.toBe(display); expect(request.unchanged).toBe(false); expect(reads).toBe(2);
		expect(request.state.warnings).toBeUndefined();
	});
	test("reports malformed or oversized warning metadata without discarding a validated graph", async () => {
		for (const warnings of [null, "warning", [123], [""], ["é".repeat(2049)], Array.from({ length: 9 }, () => "warning")]) {
			const request = new GraphRequest(async () => result(JSON.stringify({ text: "Projects", display: indexedOverview(2), warnings })),
				{ ...deps, readDisplay }, () => {});
			await request.run(projects, [], cwd, () => cwd);
			expect(request.state.display?.kind).toBe("graph");
			expect(request.state.text).toBe("Projects");
			expect(request.state.error).toBeUndefined();
			expect(request.state.warnings).toEqual(["CLI warnings are invalid or exceed the interactive limit."]);
		}
	});
});

const DOCS: readonly DocSource[] = [{ path: "docs/dispatch.md", text: "# Dispatch\n\nQueue in `src/dispatch/queue.ts`; workers live in `src/dispatch/`.\n" }];
function docOverview(codebaseId: string, extra: { truncated?: boolean; loading?: boolean } = {}) {
	const entries = [["docs/dispatch.md", "file"], ["src/dispatch", "directory"], ["src/dispatch/queue.ts", "file"],
		["src/dispatch/worker.ts", "file"], ["src/dispatch/pool.ts", "file"], ["lib/other.ts", "file"]] as const;
	return { version: 1, kind: "graph", identity: { codebaseId, name: null, localRoot: cwd, copy: "checkout" }, title: "Project overview", query: null,
		nodes: entries.map(([file, category], index) => ({ id: String(index), label: file.slice(file.lastIndexOf("/") + 1), detail: null, hit: null, category, path: file })),
		edges: [{ from: "2", to: "3", kind: "reference", label: "references", symbol: "Job", moniker: "dispatch::Job" }],
		roots: ["0"], caveats: [], truncated: true, ...extra };
}
describe("overview doc concepts", () => {
	afterEach(resetConcepts);
	test("reads checkout docs only after the overview is visible, then applies doc concepts", async () => {
		const host = pendingExecutor(), reads: { display: Display; signal: AbortSignal; visible?: Display; changes: number; docs: Deferred<readonly DocSource[]> }[] = [];
		let changes = 0;
		const request: GraphRequest = new GraphRequest(host.exec, { ...deps, readDisplay, readDocSources(display, signal) {
			const docs = deferred<readonly DocSource[]>();
			reads.push({ display, signal, visible: request.state.display, changes, docs });
			return docs.promise;
		} }, () => changes++);
		const work = request.run(GRAPH_OPERATIONS[0], [], cwd, () => cwd);
		host.pending[0].response.resolve(result(JSON.stringify({ text: "Docs overview", display: docOverview("docs-request") })));
		await work;
		const display = request.state.display;
		expect(display?.kind).toBe("graph");
		expect(reads).toHaveLength(1);
		expect(reads[0].display).toBe(display!);
		expect(reads[0].visible).toBe(display!);
		expect(reads[0].changes).toBe(2);
		expect(reads[0].signal.aborted).toBe(false);
		expect(lookupConcept("docs-request", "src/dispatch/queue.ts")).toBeUndefined();
		reads[0].docs.resolve(DOCS);
		await reads[0].docs.promise;
		expect(lookupConcept("docs-request", "src/dispatch/queue.ts")).toMatchObject({ kind: "doc", key: "doc:docs/dispatch.md", source: "docs/dispatch.md", via: "mention" });
		expect(lookupConcept("docs-request", "src/dispatch")).toMatchObject({ kind: "doc", via: "folder" });
		expect(lookupConcept("docs-request", "lib/other.ts")).toBeUndefined();
		expect(changes).toBe(2);
		// Loading overviews and other analyses never read docs.
		for (const [operation, value] of [[GRAPH_OPERATIONS[0], docOverview("docs-request", { loading: true })], [projects, docOverview("docs-request")]] as const) {
			const next = request.run(operation, [], cwd, () => cwd);
			host.pending.at(-1)!.response.resolve(result(JSON.stringify({ text: "No docs", display: value })));
			await next;
			expect(request.state.display?.kind).toBe("graph");
		}
		expect(reads).toHaveLength(1);
	});
	test("cancelled, replaced and moved requests drop their doc reads", async () => {
		const host = pendingExecutor(), reads: { signal: AbortSignal; docs: Deferred<readonly DocSource[]> }[] = [];
		let current = cwd;
		const request = new GraphRequest(host.exec, { ...deps, readDisplay, readDocSources(_display, signal) {
			const docs = deferred<readonly DocSource[]>();
			reads.push({ signal, docs });
			return docs.promise;
		} }, () => {});
		const open = async () => {
			const work = request.run(GRAPH_OPERATIONS[0], [], cwd, () => current);
			host.pending.at(-1)!.response.resolve(result(JSON.stringify({ text: "Docs overview", display: docOverview("docs-stale") })));
			await work;
			return reads.at(-1)!;
		};
		const revision = conceptRevision();
		const cancelled = await open();
		request.cancel();
		expect(cancelled.signal.aborted).toBe(true);
		cancelled.docs.resolve(DOCS); await cancelled.docs.promise;
		const replaced = await open();
		const replacement = request.run(projects, [], cwd, () => current);
		expect(replaced.signal.aborted).toBe(true);
		replaced.docs.resolve(DOCS); await replaced.docs.promise;
		host.pending.at(-1)!.response.resolve(result(JSON.stringify({ text: "Projects", display: null })));
		await replacement;
		const moved = await open();
		current = path.resolve("another-docs-checkout");
		moved.docs.resolve(DOCS); await moved.docs.promise;
		expect(reads).toHaveLength(3);
		expect(lookupConcept("docs-stale", "src/dispatch/queue.ts")).toBeUndefined();
		expect(conceptRevision()).toBe(revision);
	});
	test("newer accepted overviews win when different request instances finish their doc reads out of order", async () => {
		const host = pendingExecutor(), reads: { signal: AbortSignal; docs: Deferred<readonly DocSource[]> }[] = [];
		const dependencies: GraphOverviewDependencies = { ...deps, readDisplay, readDocSources(_display, signal) {
			const docs = deferred<readonly DocSource[]>();
			reads.push({ signal, docs });
			return docs.promise;
		} };
		const popup = new GraphRequest(host.exec, dependencies, () => {});
		const page = new GraphRequest(host.exec, dependencies, () => {});
		const old = popup.run(GRAPH_OPERATIONS[0], [], cwd, () => cwd);
		host.pending[0].response.resolve(result(JSON.stringify({ text: "Old overview", display: docOverview("docs-shared-order") })));
		await old;
		const newer = page.run(GRAPH_OPERATIONS[0], [], cwd, () => cwd);
		host.pending[1].response.resolve(result(JSON.stringify({ text: "New overview", display: docOverview("docs-shared-order") })));
		await newer;
		expect(reads).toHaveLength(2);
		expect(reads[0].signal.aborted).toBe(false);
		reads[1].docs.resolve([{ ...DOCS[0], text: DOCS[0].text.replace("# Dispatch", "# Updated dispatch") }]);
		await reads[1].docs.promise;
		const color = lookupConcept("docs-shared-order", "src/dispatch/queue.ts"), revision = conceptRevision();
		expect(color).toMatchObject({ kind: "doc", title: "Updated dispatch" });
		reads[0].docs.resolve(DOCS);
		await reads[0].docs.promise;
		expect(lookupConcept("docs-shared-order", "src/dispatch/queue.ts")).toBe(color!);
		expect(conceptRevision()).toBe(revision);
	});
	test("a failing doc reader keeps the graph and its reference communities", async () => {
		for (const failure of [async () => { throw new Error("docs unreadable"); }, () => { throw new Error("reader crashed"); }]) {
			resetConcepts();
			const value = docOverview("docs-failure", { truncated: false });
			const request = new GraphRequest(async () => result(JSON.stringify({ text: "Complete overview", display: value })), { ...deps, readDisplay, readDocSources: failure }, () => {});
			await request.run(GRAPH_OPERATIONS[0], [], cwd, () => cwd);
			await settle();
			const display = request.state.display, inferred = display?.kind === "graph" ? inferConcepts(display).assignments.get("2") : undefined;
			expect(request.state.error).toBeUndefined();
			expect(inferred).toBeDefined();
			expect(lookupConcept("docs-failure", "src/dispatch/queue.ts")).toMatchObject({ kind: "reference", key: inferred!.key });
		}
	});
});

type View = Omit<NativeView, "describe" | "handleKey" | "handleNativeEvent"> & { describe(cx: DescribeContext): NativeNode; handleKey(key: NativeKey): boolean; handleNativeEvent(event: NativeUiEvent): void };
function harness(extra: Partial<GraphOverviewDependencies> = {}) {
	const executor = pendingExecutor();
	const views: View[] = [], answers: (string | undefined)[] = [], prompts: string[] = [], notifications: string[] = [];
	let renders = 0;
	let widget: NativeView | undefined;
	const ui = { requestRender() {}, size: () => ({ columns: 80, rows: 24 }) };
	const keys = { matches: (input: NativeKey, action: string) => input.id === action };
	const ctx = { cwd, hasUI: true, ui: {
		custom(factory: (ui: unknown, theme: unknown, keys: unknown, done: (value: string | undefined) => void) => View) {
			const pending = Promise.withResolvers<string | undefined>();
			views.push(factory(ui, {}, keys, pending.resolve));
			return pending.promise;
		},
		setWidget(_key: string, factory: ((ui: unknown, theme: unknown) => NativeView) | undefined) {
			widget = factory?.(ui, {});
			const root = widget?.describe?.(native);
			const content = root?.c?.find(child => !("k" in child) && child.handleNativeEvent);
			if (content) views.push(content as View);
		},
		input: async (title: string) => { prompts.push(title); return answers.shift(); },
		notify: (message: string) => notifications.push(message),
	} } as unknown as ExtensionContext;
	const pi = { exec: executor.exec } as ExtensionAPI;
	const overview = createGraphOverview(pi, { ...deps, host: fakeHost(() => { renders++; }), ...extra });
	return { ...executor, overview, ctx, views, answers, prompts, notifications, get renders() { return renders; }, get widget() { return widget; } };
}
async function settle(): Promise<void> { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); }
function action(view: View, act: string): void { view.handleNativeEvent({ type: "action", key: "", act, mods: [] }); }

describe("native overview popup", () => {
	test("defaults to complete indexed overview, shows configured CLI evidence and cancels immediately on Escape", async () => {
		const h = harness(); const open = h.overview.open(h.ctx);
		expect(h.pending[0].args).toEqual(["graph", "--json", "overview", "--"]);
		const body = h.views[0].describe(native);
		expect(content(body)).not.toContain(cwd);
		expect(nodes(body).find(node => node.key === "activity")).toBeDefined();
		expect(nodes(body).some(node => node.k === "spinner")).toBe(true);
		const still = h.views[0].describe({ ...native, reduceMotion: true });
		expect(nodes(still).find(node => node.key === "activity")).toBeDefined();
		expect(nodes(still).some(node => node.k === "spinner")).toBe(false);
		action(h.views[0], "info");
		expect(content(h.views[0].describe(native))).toContain(cwd);
		action(h.views[0], "info");
		h.views[0].handleKey(key("tui.select.cancel"));
		await open;
		expect(h.pending[0].options?.signal?.aborted).toBe(true);
	});
	test("native selection prompts required endpoints, uses exact CLI family and never starts extra work on observations", async () => {
		const h = harness(); const open = h.overview.open(h.ctx);
		h.answers.push("fromSymbol", "toSymbol");
		action(h.views[0], "analyses");
		h.views[0].handleNativeEvent({ type: "activate", key: "analyses", item: "call-path" });
		await settle();
		expect(h.prompts).toEqual(["Shortest call path · From symbol", "Shortest call path · To symbol"]);
		expect(h.pending[0].options?.signal?.aborted).toBe(true);
		expect(h.pending[1].args).toEqual(["graph", "--json", "call-path", "--", "fromSymbol", "toSymbol"]);
		h.overview.observe({ type: "tool_call", toolName: "mcp__semctx_trace", toolCallId: "one", input: {} }, h.ctx);
		expect(h.pending).toHaveLength(2);
		h.overview.reset(); await open;
		expect(h.pending[1].options?.signal?.aborted).toBe(true);
	});
	test("groups every analysis into a compact chooser and keeps the map request alive on Escape", async () => {
		const h = harness(); const open = h.overview.open(h.ctx);
		action(h.views[0], "analyses");
		const initial = nodes(h.views[0].describe(native)).filter(node => node.k === "item");
		expect(initial.map(node => node.key)).toEqual(["overview", "projects", "imports", "symbol-edges", "external-links"]);
		const tabs = nodes(h.views[0].describe(native)).find(node => node.k === "tabs");
		if (!tabs || tabs.k !== "tabs") throw new Error("Missing analysis tabs");
		const reachable: string[] = [];
		for (const group of tabs.p!.items) {
			h.views[0].handleNativeEvent({ type: "select", key: "analysis-groups", item: group.id });
			const items = nodes(h.views[0].describe(native)).filter(node => node.k === "item");
			expect(items.length).toBeLessThanOrEqual(7);
			reachable.push(...items.flatMap(node => node.key ? [node.key] : []));
		}
		expect(reachable.sort()).toEqual(GRAPH_OPERATIONS.map(operation => operation.id).sort());
		h.views[0].handleKey(key("tui.select.cancel"));
		expect(h.pending[0].options?.signal?.aborted).toBe(false);
		expect(nodes(h.views[0].describe(native)).some(node => node.key === "chooser")).toBe(false);
		h.views[0].handleKey(key("tui.select.cancel")); await open;
	});
	test("keyboard group navigation runs the selected analysis and retains argument prompts", async () => {
		const h = harness(); const open = h.overview.open(h.ctx);
		h.answers.push("start", "finish");
		h.views[0].handleKey(key("a", "a"));
		h.views[0].handleKey(key("right"));
		h.views[0].handleKey(key("right"));
		expect(nodes(h.views[0].describe(native)).filter(node => node.k === "item").map(node => node.key)).toEqual(["call-graph", "call-path", "cycles"]);
		h.views[0].handleKey(key("tui.select.down"));
		h.views[0].handleKey(key("tui.select.confirm"));
		await settle();
		expect(h.prompts).toEqual(["Shortest call path · From symbol", "Shortest call path · To symbol"]);
		expect(h.pending[1].args).toEqual(["graph", "--json", "call-path", "--", "start", "finish"]);
		h.overview.reset(); await open;
	});
	test("the standalone references page exposes late matches and complete returned source with or without native rendering", async () => {
		const h = harness({ readDisplay, createInspector: (display, render, raw, presentation) =>
			new SemctlInspector(display, render, undefined, raw, "body", presentation) });
		const open = h.overview.open(h.ctx);
		try {
			h.pending[0].response.resolve(result(JSON.stringify({ text: "Original overview" })));
			await settle();
			const overview = h.views[0];
			expect(overview.render(120).join("\n")).toContain("A analyses");
			h.answers.push("main");
			overview.handleKey(key("a", "a"));
			overview.handleKey(key("right"));
			overview.handleKey(key("tui.select.down"));
			overview.handleKey(key("tui.select.down"));
			const chooser = overview.render(120).join("\n");
			expect(chooser).toContain("[Symbols]");
			expect(chooser).toContain("> References");
			expect(chooser).not.toContain("Original overview");
			overview.handleKey(key("tui.select.confirm"));
			await settle();
			expect(h.pending[1].args).toEqual(["graph", "--json", "references", "--", "main"]);

			const snippet = Array.from({ length: 20 }, (_, i) => `returned source line ${i + 1}`).join("\n");
			const hits: Hit[] = Array.from({ length: 8 }, (_, i) => ({
				path: `src/match-${i + 1}.ts`, symbol: "main", qualifiedName: null, language: "typescript", kind: null, score: null,
				range: null, nameRange: null, chunk: { lineStart: 1, lineEnd: 1, byteStart: 0, byteEnd: 1 }, codebaseId: "current",
				snippet: i === 7 ? snippet : null, snippetStartLine: i === 7 ? 1 : null, snippetEndLine: i === 7 ? 20 : null,
				snippetStartByte: null, snippetEndByte: null,
				binding: { state: "not-probed", reason: null },
			}));
			const display: Display = { version: 1, kind: "batch", identity: { codebaseId: "current", name: null, localRoot: cwd, copy: "checkout" },
				symbols: [{ symbol: "main", hits }] };
			h.pending[1].response.resolve(result(JSON.stringify({ text: "Original reference locations", display })));
			await settle();
			const view = h.views[1];
			const described = () => nodes(view.describe(native));
			const visible = () => described().filter(n => /^match-\d+$/.test(n.key ?? "") && !n.p?.hidden);
			expect(visible()).toHaveLength(6);
			const heading = described().find(n => n.key === "batch-group-0");
			expect(heading?.p).toMatchObject({ spans: [{ t: "main · 8 matches", s: "muted" }] });
			expect(content(view.describe(native))).toContain("↑/↓ select match · Enter source");
			expect(described().find(n => n.key === "result-rows")?.p?.aria).toBe("Show 2 more results (E)");
			view.handleKey(key("e", "e"));
			expect(visible()).toHaveLength(8);
			for (let i = 0; i < hits.length; i++) view.handleKey(key("tui.select.down"));
			view.handleKey(key("tui.select.confirm"));
			expect(described().find(n => n.key === "hit-7")?.reveal?.at).toBe("nearest");
			expect(visible().flatMap(nodes).find(n => n.k === "code")?.p).toMatchObject({ text: snippet, wrap: true });
			const fold = described().find(n => n.key === "result-rows")?.p?.actions?.click;
			if (!fold) throw new Error("Missing fold action");
			action(view, fold);
			expect(visible()).toHaveLength(6);
			view.handleKey(key("shift+e", "E"));
			expect(visible().flatMap(nodes).find(n => n.k === "code")?.p?.text).toBe(snippet);
			view.handleKey(key("tui.select.pageDown"));
			expect(described().find(n => n.key === "body")?.scroll?.by).toBe("page-down");

			view.handleKey(key("a", "a"));
			view.handleKey(key("tui.select.cancel"));
			const firstPage = view.render(120);
			expect(firstPage).toContain("Original reference locations");
			expect(firstPage).toContain("Returned source");
			expect(firstPage).not.toContain("returned source line 20");
			view.handleKey(key("tui.select.pageDown"));
			expect(view.render(120).join("\n")).toContain("returned source line 20");
			expect(h.pending).toHaveLength(2);
		} finally { h.overview.reset(); await open; }
	});
	test("appearance popup and refresh retain the existing inspector and selected node without extra requests", async () => {
		const appearance = new GraphAppearanceStore(); let inspectors = 0;
		const h = harness({ appearance, readDisplay, createInspector: (display, render, raw, presentation) => {
			inspectors++;
			return new SemctlInspector(display, render, undefined, raw, "body", presentation);
		} });
		const open = h.overview.open(h.ctx), display = indexedOverview(2);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "Complete original graph",
			display: { ...display, nodes: display.nodes.map(node => ({ ...node, detail: `Selected file ${node.id}` })) } })));
		await settle();
		h.views[0].describe(native);
		h.views[0].handleKey(key("tui.select.down"));
		expect(content(h.views[0].describe(native))).toContain("Selected file 0");
		action(h.views[0], "info");
		expect(content(h.views[0].describe(native))).not.toContain("Selected file 0");
		h.views[0].handleKey(key("tui.select.down"));
		h.views[0].handleKey(key("tui.select.cancel"));
		expect(content(h.views[0].describe(native))).toContain("Selected file 0");
		expect(h.pending).toHaveLength(1);
		action(h.views[0], "appearance");
		expect(h.views).toHaveLength(2);
		action(h.views[1], "appearance:layout:radial");
		action(h.views[1], "appearance:motion:off");
		action(h.views[1], "appearance:color:neutral");
		expect(appearance.state.value.layout).toBe("radial");
		expect(content(h.views[0].describe(native))).toContain("Selected file 0");
		expect(inspectors).toBe(1);
		expect(h.pending).toHaveLength(1);
		action(h.views[1], "close");
		action(h.views[0], "refresh");
		expect(content(h.views[0].describe(native))).toContain("Selected file 0");
		h.pending[1].response.resolve(result("", { code: 1, stderr: "Refresh unavailable" }));
		await settle();
		const retained = h.views[0].describe(native);
		expect(content(retained)).toContain("Selected file 0");
		expect(nodes(retained).some(node => node.p?.title?.includes("Refresh unavailable"))).toBe(true);
		expect(inspectors).toBe(1);
		h.overview.reset(); await open;
		const before = appearance.state.value;
		action(h.views[1], "appearance:layout:layers");
		expect(appearance.state.value).toBe(before);
	});
	test("project analyses show structured warnings in native and terminal output without replacing the inspector", async () => {
		const h = harness({ readDisplay, createInspector: () => ({
			describe: () => ({ k: "text", p: { text: "Validated projects inspector" } }), render: () => ["Validated projects inspector"],
		}) });
		const open = h.overview.open(h.ctx);
		try {
			h.pending[0].response.resolve(result(JSON.stringify({ text: "Overview", display: null })));
			await settle();
			action(h.views[0], "analyses");
			h.views[0].handleNativeEvent({ type: "activate", key: "analyses", item: "projects" });
			await settle();
			expect(h.pending[1].args).toEqual(["graph", "--json", "projects", "--"]);
			const warning = "the graph answer is partial (project imports are incomplete)";
			h.pending[1].response.resolve(result(JSON.stringify({ text: "Project records", display: indexedOverview(2), warnings: [warning] }),
				{ stderr: `warning: ${warning}\n` }));
			await settle();
			const view = h.views[1];
			const body = content(view.describe(native));
			expect(body).toContain("Validated projects inspector");
			expect(body).toContain(`Warning: ${warning}`);
			expect(body).not.toContain("Map refresh failed");
			expect(view.render(120)).toEqual(expect.arrayContaining([`Warning: ${warning}`, "Project records"]));
			action(view, "info");
			expect(content(view.describe(native))).toContain(`Warning: ${warning}`);
		} finally { h.overview.reset(); await open; }
	});
	test("a failed standalone analysis shows its error in the result pane", async () => {
		const h = harness(), open = h.overview.open(h.ctx);
		try {
			action(h.views[0], "analyses");
			h.views[0].handleNativeEvent({ type: "activate", key: "analyses", item: "projects" });
			await settle();
			const view = h.views[1];
			expect(content(view.describe(native))).toContain("Running analysis");
			h.pending[1].response.resolve(result("", { code: 1, stderr: "Project graph is still loading" }));
			await settle();
			const body = nodes(view.describe(native)).find(n => n.key === "body")!;
			expect(content(body)).toContain("Project graph is still loading");
			expect(content(view.describe(native))).toContain("Analysis unavailable");
		} finally { h.overview.reset(); await open; }
	});
	test("provenance and original producer diagnostics stay out of the map until requested", async () => {
		const h = harness({ readDisplay, readStatusUpdate: params => params && typeof params === "object" && "root" in params
			? { root: String(params.root), indicator: { text: "Producer is ready", tone: "success", symbol: "status.success" }, details: "Raw producer job identity" } : undefined });
		const open = h.overview.open(h.ctx);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "Complete original graph", display: indexedOverview(2) }))); await settle();
		h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status", params: { root: cwd } }, h.ctx);
		expect(content(h.views[0].describe(native))).not.toContain("Raw producer job identity");
		expect(content(h.views[0].describe(native))).not.toContain("configured semctl CLI");
		h.views[0].handleKey(key("i", "i"));
		expect(content(h.views[0].describe(native))).toContain("configured semctl CLI");
		h.views[0].handleNativeEvent({ type: "toggle", key: "producer", collapsed: false });
		expect(content(h.views[0].describe(native))).toContain("Raw producer job identity");
		h.overview.reset(); await open;
	});
	test("correlates only actual semctx requests and scoped producer snapshots; reduced motion never invents activity", async () => {
		const h = harness({ readStatusUpdate: params => {
			if (!params || typeof params !== "object" || !("root" in params) || !("text" in params)) return undefined;
			return { root: String(params.root), indicator: { text: String(params.text), tone: "accent", symbol: "status.running" }, summary: String(params.text) };
		} });
		const open = h.overview.open(h.ctx);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "Projects complete" })));
		await settle();
		h.overview.observe({ type: "tool_call", toolName: "mcp__other_trace", toolCallId: "not-semctx" }, h.ctx);
		expect(nodes(h.views[0].describe(native)).filter(node => node.p?.role === "semctl.live.traffic")).toEqual([]);
		h.overview.observe({ type: "tool_call", toolName: "write", input: { path: "xd://mcp__semctx_call_graph" }, toolCallId: "call" }, h.ctx);
		expect(nodes(h.views[0].describe(native)).some(node => node.p?.title?.includes("call_graph"))).toBe(true);
		h.overview.observe({ type: "tool_result", toolCallId: "other" }, h.ctx);
		expect(nodes(h.views[0].describe(native)).some(node => node.p?.title?.includes("call_graph"))).toBe(true);
		h.overview.observe({ type: "tool_result", toolCallId: "call" }, h.ctx);
		expect(nodes(h.views[0].describe(native)).some(node => node.p?.title?.includes("call_graph"))).toBe(false);
		expect(nodes(h.views[0].describe(native)).some(n => n.k === "spinner")).toBe(false);
		h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status", params: { root: path.resolve("unrelated"), text: "private other checkout" } }, h.ctx);
		expect(content(h.views[0].describe(native))).not.toContain("private other checkout");
		h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status", params: { root: cwd, text: "7 files embedded, job running" } }, h.ctx);
		expect(content(h.views[0].describe(native))).toContain("7 files embedded, job running");
		expect(content(h.views[0].describe(native))).not.toContain("Last producer observation:");
		expect(nodes(h.views[0].describe(native)).some(n => n.k === "spinner")).toBe(true);
		expect(nodes(h.views[0].describe({ ...native, reduceMotion: true })).some(n => n.k === "spinner")).toBe(false);
		expect(h.pending).toHaveLength(1);
		h.overview.reset(); await open;
	});
	test("replacement, checkout switching and shutdown reset abort pending CLI work and close native views", async () => {
		const h = harness();
		const first = h.overview.open(h.ctx), second = h.overview.open(h.ctx);
		await first;
		expect(h.pending[0].options?.signal?.aborted).toBe(true);
		h.overview.observe({ type: "session_switch" }, { ...h.ctx, cwd: path.resolve("different") });
		await second;
		expect(h.pending[1].options?.signal?.aborted).toBe(true);
		const third = h.overview.open(h.ctx);
		h.overview.reset(); await third;
		expect(h.pending[2].options?.signal?.aborted).toBe(true);
	});
	test("native errors stay visible and page scrolling and read-only refresh work", async () => {
		const h = harness(); const open = h.overview.open(h.ctx);
		h.pending[0].response.resolve(result("", { code: 1, stderr: "graph service unavailable" })); await settle();
		const failed = h.views[0].describe(native);
		expect(nodes(failed).some(node => node.p?.title?.includes("graph service unavailable"))).toBe(true);
		action(h.views[0], "info");
		expect(content(h.views[0].describe(native))).toContain("graph service unavailable");
		h.views[0].handleKey(key("tui.select.pageDown"));
		expect(nodes(h.views[0].describe(native)).find(n => n.key === "body")?.scroll?.by).toBe("page-down");
		action(h.views[0], "refresh");
		expect(h.pending).toHaveLength(2);
		expect(content(h.views[0].describe(native))).not.toContain("graph service unavailable");
		h.overview.reset(); await open;
	});
	test("only correlated requests in the graph codebase highlight native nodes", async () => {
		const display: Display = { version: 1, kind: "graph", identity: { codebaseId: "current", localRoot: cwd, name: null, copy: "checkout" },
			title: "Projects", query: null, nodes: [{ id: "root", label: "run", detail: null, hit: null }], edges: [], roots: ["root"], caveats: [], truncated: false };
		const h = harness({ readDisplay, createInspector: (data, render) => new SemctlInspector(data, render) });
		const open = h.overview.open(h.ctx);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "Complete projects", display }))); await settle();
		const highlighted = () => nodes(h.views[0].describe(native)).some(n =>
			n.p?.title?.startsWith("run\n") && n.p.title.includes("Active request target"));
		h.overview.observe({ type: "tool_call", toolName: "mcp__semctx_trace", input: { symbol: "run" }, toolCallId: "unscoped" }, h.ctx);
		expect(highlighted()).toBe(false);
		h.overview.observe({ type: "tool_result", toolCallId: "unscoped" }, h.ctx);
		h.overview.observe({ type: "tool_call", toolName: "mcp__semctx_trace", input: { symbol: "run", codebase: "foreign" }, toolCallId: "foreign" }, h.ctx);
		expect(highlighted()).toBe(false);
		h.overview.observe({ type: "tool_call", toolName: "write", input: { path: "xd://mcp__semctx_trace",
			content: JSON.stringify({ symbol: "run", codebase: "current" }) }, toolCallId: "matched" }, h.ctx);
		expect(highlighted()).toBe(true);
		h.overview.observe({ type: "tool_result", toolCallId: "foreign" }, h.ctx);
		expect(highlighted()).toBe(true);
		h.overview.observe({ type: "tool_result", toolCallId: "matched" }, h.ctx);
		expect(highlighted()).toBe(false);
		h.overview.reset(); await open;
	});
	test("real producer progress stays below full until completion and details remain folded", async () => {
		const h = harness({ readStatusUpdate });
		const open = h.overview.open(h.ctx);
		for (const state of ["running", "completed"]) {
			for (const files_embedded of state === "running" ? [3, 9, 10] : [10]) {
				h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status", params: { version: 1,
					status: { root: cwd, codebase_id: "current", last_error: null, sync_progress: null,
						running: false, pending_triggers: 0, watcher: "active", first_index: "ready",
						last_job_id: "diagnostic-job", embedding: { job_id: "diagnostic-job", state, files_embedded,
							files_to_embed: 10, files_failed: 0, error: null } } } }, h.ctx);
				const body = h.views[0].describe(native);
				const meter = nodes(body).find(node => node.k === "meter");
				if (!meter || meter.k !== "meter") throw new Error("Missing producer meter");
				if (state === "completed") expect(meter.p?.value).toBe(1);
				else { expect(meter.p?.value).toBeGreaterThan(0); expect(meter.p?.value).toBeLessThan(1); }
				expect(content(body)).not.toContain("diagnostic-job");
			}
		}
		action(h.views[0], "info");
		h.views[0].handleNativeEvent({ type: "toggle", key: "producer", collapsed: false });
		expect(content(h.views[0].describe(native))).toContain("diagnostic-job");
		h.overview.reset(); await open;
	});
	test("old hosts without native custom/input/exec receive CLI guidance instead of a TypeError", async () => {
		const h = harness();
		const noCustom = { ...h.ctx, ui: { ...h.ctx.ui, custom: undefined } } as unknown as ExtensionContext;
		await h.overview.open(noCustom);
		expect(h.pending).toHaveLength(0);
		expect(h.notifications.at(-1)).toContain("semctl graph --json overview");
		await createGraphOverview({} as ExtensionAPI, deps).open(h.ctx);
		expect(h.pending).toHaveLength(0);
		const noInput = { ...h.ctx, ui: { ...h.ctx.ui, input: undefined } } as unknown as ExtensionContext;
		const open = h.overview.open(noInput);
		action(h.views[0], "analyses");
		h.views[0].handleNativeEvent({ type: "activate", key: "analyses", item: "trace" });
		await settle();
		expect(h.notifications.at(-1)).toContain("semctl graph --json trace");
		expect(h.pending.every(call => call.args[2] === "overview")).toBe(true);
		h.overview.reset(); await open;
	});
});

describe("native live graph popup", () => {
	test("keeps the selected preview mounted for equivalent results and updates warnings, indexing and motion", async () => {
		const h = harness({ readDisplay, readDocSources: async () => [] });
		const styled: DescribeContext = { ...native, feature: name => name === "styles" };
		const graph = indexedOverview(2);
		graph.identity.codebaseId = "equivalent-live-refresh";
		graph.nodes[0].path = "src/api/a.ts"; graph.nodes[1].path = "src/db/b.ts";
		const show = (view: View, cx = styled) => nodes(view.describe(cx));
		try {
			await h.overview.togglePopup(h.ctx);
			const view = h.views[0], warm = h.overview.warm(h.ctx);
			h.pending[0].response.resolve(result(JSON.stringify({ text: "Map", display: graph })));
			await warm;
			const dot = show(view).map(asNativeElement).find(node => node?.p.attrs?.["data-node"]);
			action(view, dot!.p.actions!.click!);
			const selected = show(view), well = selected.find(node => node.key === "graph-well");
			expect(well).toBeDefined();

			action(view, "refresh");
			const warning = "the graph answer is partial (catalog coverage is incomplete)";
			const { nodes: files, ...rest } = graph;
			const refresh = h.overview.warm(h.ctx);
			h.pending[1].response.resolve(result(JSON.stringify({ display: { nodes: files, ...rest }, text: "Updated report", warnings: [warning] }, null, 2),
				{ stderr: `warning: ${warning}\n` }));
			await refresh;
			const stable = show(view);
			expect(stable.find(node => node.key === "graph-well")).toBe(well);
			expect(stable.find(node => node.key === "query-warning")?.p?.text).toBe(`Warning: ${warning}`);
			expect(stable.some(node => node.p?.role === "semctl.live.warning")).toBe(false);
			expect(view.render(120)).toContain(`Warning: ${warning}`);
			expect(asNativeElement(stable.find(node => node.key === "graph-preview")!)?.p.attrs?.["data-motion"]).toBe("full");
			const stillContext = { ...styled, reduceMotion: true };
			const still = show(view, stillContext);
			expect(asNativeElement(still.find(node => node.key === "graph-preview")!)?.p.attrs?.["data-motion"]).toBe("reduced");

			action(view, "refresh");
			const changed = h.overview.warm(h.ctx);
			h.pending[2].response.resolve(result(JSON.stringify({ text: "File failed", display: {
				...graph, nodes: graph.nodes.map(node => ({ ...node, indexing: "failed" })),
			} })));
			await changed;
			const updated = show(view, stillContext);
			expect(updated.find(node => node.key === "query-warning")).toBeUndefined();
			expect(asNativeElement(updated.find(node => node.key === "graph-preview")!)?.p.attrs?.["data-motion"]).toBe("reduced");
			expect(updated.map(asNativeElement).some(node => node?.p.attrs?.["aria-pressed"] === true && node.p.attrs["data-indexing"] === "failed")).toBe(true);
		} finally { h.overview.reset(); }
	});
	test("keeps the last valid map through refresh failure and cancels queued work on checkout reset", async () => {
		const display: Display = { version: 1, kind: "graph", identity: { codebaseId: "popup-current", localRoot: cwd, name: null, copy: "checkout" },
			title: "Project overview", query: null, nodes: [{ id: "a", label: "a.ts", category: "file", path: "src/a.ts", detail: null, hit: null }],
			edges: [], roots: ["a"], caveats: [], truncated: false };
		const h = harness({ readDisplay });
		await h.overview.togglePopup(h.ctx);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "map", display }))); await settle();
		h.views[0].handleNativeEvent({ type: "toggle", key: "groups", collapsed: false });
		const showsMap = (root: NativeNode) => content(root).includes("1 file");
		expect(showsMap(h.views[0].describe(native))).toBe(true);
		action(h.views[0], "refresh");
		action(h.views[0], "refresh");
		expect(showsMap(h.views[0].describe(native))).toBe(true);
		expect(h.pending).toHaveLength(2);
		h.pending[1].response.resolve(result("", { code: 1, stderr: "offline" })); await settle();
		expect(h.pending).toHaveLength(3);
		h.pending[2].response.resolve(result("", { code: 1, stderr: "still offline" })); await settle();
		const failed = h.views[0].describe(native);
		expect(showsMap(failed)).toBe(true);
		expect(nodes(failed).some(node => typeof node.p?.title === "string" && node.p.title.includes("still offline"))).toBe(true);
		action(h.views[0], "refresh");
		h.ctx.cwd = path.resolve("another-popup-checkout");
		h.overview.observe({ type: "tool_result", toolCallId: "untracked" }, h.ctx);
		expect(h.pending[3].options?.signal?.aborted).toBe(true);
		h.pending[3].response.resolve(result(JSON.stringify({ text: "stale", display }))); await settle();
		await h.overview.togglePopup(h.ctx);
		expect(showsMap(h.views[1].describe(native))).toBe(false);
		h.overview.reset();
	});
	test("reuses the cached map after toggling without rerunning the graph CLI", async () => {
		const h = harness();
		await h.overview.togglePopup(h.ctx);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "empty", display: null }))); await settle();
		action(h.views[0], "close");
		await h.overview.togglePopup(h.ctx);
		expect(h.pending).toHaveLength(1);
		h.overview.reset();
	});
	test("hides the popup while the full page is open and restores it unchanged on close", async () => {
		const h = harness({ readDisplay });
		await h.overview.togglePopup(h.ctx);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "map", display: indexedOverview(2) }))); await settle();
		const hidden = () => (h.widget?.describe?.(native) as NativeNode | undefined)?.p?.hidden;
		h.views[0].handleNativeEvent({ type: "toggle", key: "groups", collapsed: false });
		expect(hidden()).toBe(false);
		action(h.views[0], "expand"); await settle();
		// One dialog owns focus while the page is open; the popup stays mounted with its state.
		expect(hidden()).toBe(true);
		h.views.at(-1)!.handleKey(key("tui.select.cancel")); await settle();
		expect(hidden()).toBe(false);
		expect(nodes(h.views[0].describe(native)).find(node => node.k === "section" && node.key === "groups")?.p?.collapsed).toBe(false);
		h.overview.reset();
	});
	test("reopening retries a failed startup read instead of caching the failure forever", async () => {
		const h = harness({ readDisplay });
		const startup = h.overview.warm(h.ctx);
		h.pending[0].response.resolve(result("", { code: 1, stderr: "Graph layer is loading" }));
		await startup;
		await h.overview.togglePopup(h.ctx);
		expect(h.pending).toHaveLength(2);
		h.pending[1].response.resolve(result(JSON.stringify({ text: "Available files", display: indexedOverview(2) })));
		await settle();
		expect(content(h.views[0].describe(native))).toContain("2 files");
		expect(content(h.views[0].describe(native))).not.toContain("Map refresh failed");
		h.overview.reset();
	});
	test("embedding changes refresh an open map before completion and coalesce overlapping observations", async () => {
		const h = harness({ readDisplay, readStatusUpdate });
		await h.overview.togglePopup(h.ctx);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "Available files", display: indexedOverview(2) })));
		await settle();
		const status = { root: cwd, codebase_id: "A", running: false, pending_triggers: 0, last_error: null,
			first_index: { embedding: { job_id: "current" } }, sync_progress: null, watcher: "active", last_job_id: "current",
			embedding: { job_id: "current", state: "running", files_embedded: 0, files_to_embed: 2, files_failed: 0, error: null } };
		const observe = (value: Record<string, unknown>) => h.overview.observe({
			server: "semctx", method: "notifications/semctl/sync_status", params: { version: 1, status: value },
		}, h.ctx);
		observe(status);
		expect(h.pending).toHaveLength(2);
		expect(content(h.views[0].describe(native))).toContain("2 files");
		observe({ ...status, running: true, sync_progress: { scanning: { root: cwd } } });
		const failed = { ...status, embedding: { ...status.embedding, state: "failed", files_failed: 2 } };
		observe(failed);
		observe(failed);
		expect(h.pending).toHaveLength(2);
		h.pending[1].response.resolve(result(JSON.stringify({ text: "Previous structure", display: indexedOverview(2) })));
		await settle();
		expect(h.pending).toHaveLength(3);
		h.pending[2].response.resolve(result(JSON.stringify({ text: "Updated structure", display: indexedOverview(3) })));
		await settle();
		expect(content(h.views[0].describe(native))).toContain("3 files");
		observe(failed);
		observe({ ...failed, root: path.resolve("another-checkout") });
		expect(h.pending).toHaveLength(3);
		h.overview.reset();
	});
	test("loading layers refresh only while the popup is open and stop after recovery or failure", async () => {
		const scheduled: { callback: () => void; cancelled: boolean }[] = [];
		const h = harness({ readDisplay, scheduleRefresh(callback) {
			const timer = { callback, cancelled: false }; scheduled.push(timer);
			return () => { timer.cancelled = true; };
		} });
		await h.overview.togglePopup(h.ctx);
		const loading = { ...indexedOverview(2), loading: true, truncated: true };
		h.pending[0].response.resolve(result(JSON.stringify({ text: "Links restoring", display: loading })));
		await settle();
		expect(content(h.views[0].describe(native))).toContain("2 files");
		expect(scheduled).toHaveLength(1);
		scheduled[0].callback();
		expect(h.pending).toHaveLength(2);
		h.pending[1].response.resolve(result(JSON.stringify({ text: "Links ready", display: indexedOverview(2) })));
		await settle();
		expect(scheduled).toHaveLength(1);
		action(h.views[0], "refresh");
		h.pending[2].response.resolve(result(JSON.stringify({ text: "Links restoring again", display: loading })));
		await settle();
		expect(scheduled).toHaveLength(2);
		action(h.views[0], "close");
		expect(scheduled[1].cancelled).toBe(true);
		scheduled[1].callback();
		expect(h.pending).toHaveLength(3);
		await h.overview.togglePopup(h.ctx);
		expect(scheduled).toHaveLength(3);
		scheduled[2].callback();
		h.pending[3].response.resolve(result("", { code: 1, stderr: "Permission denied" }));
		await settle();
		expect(scheduled).toHaveLength(3);
		expect(content(h.views[1].describe(native))).toContain("2 files");
		expect(nodes(h.views[1].describe(native)).some(node => node.p?.title?.includes("Permission denied"))).toBe(true);
		h.overview.reset();
	});
	test("progress counts of one job coalesce into one trailing refresh; a job state change refreshes at once", async () => {
		const scheduled: { callback: () => void; delay: number; cancelled: boolean }[] = [];
		const h = harness({ readDisplay, readStatusUpdate, readDocSources: async () => [], scheduleRefresh(callback, delay) {
			const timer = { callback, delay, cancelled: false }; scheduled.push(timer);
			return () => { timer.cancelled = true; };
		} });
		await h.overview.togglePopup(h.ctx);
		const map = JSON.stringify({ text: "Available files", display: indexedOverview(2) });
		h.pending[0].response.resolve(result(map)); await settle();
		const status = { root: cwd, codebase_id: "A", running: false, pending_triggers: 0, last_error: null,
			first_index: { embedding: { job_id: "current" } }, sync_progress: null, watcher: "active", last_job_id: "current",
			embedding: { job_id: "current", state: "running", files_embedded: 0, files_to_embed: 10, files_failed: 0, error: null } };
		const observe = (value: Record<string, unknown>) => h.overview.observe({
			server: "semctx", method: "notifications/semctl/sync_status", params: { version: 1, status: value },
		}, h.ctx);
		const progress = (files_embedded: number) => observe({ ...status, embedding: { ...status.embedding, files_embedded } });
		const progressTimers = () => scheduled.filter(timer => timer.delay === 30_000);
		observe(status);
		expect(h.pending).toHaveLength(2);
		h.pending[1].response.resolve(result(map)); await settle();
		for (const files of [1, 2, 3, 4]) progress(files);
		expect(h.pending).toHaveLength(2);
		expect(progressTimers()).toHaveLength(1);
		progressTimers()[0].callback();
		expect(h.pending).toHaveLength(3);
		h.pending[2].response.resolve(result(map)); await settle();
		progress(5); progress(6);
		expect(progressTimers()).toHaveLength(2);
		expect(h.pending).toHaveLength(3);
		observe({ ...status, embedding: { ...status.embedding, files_embedded: 6, state: "failed", files_failed: 4 } });
		expect(progressTimers()[1].cancelled).toBe(true);
		expect(h.pending).toHaveLength(4);
		progressTimers()[1].callback();
		expect(h.pending).toHaveLength(4);
		h.pending[3].response.resolve(result(map)); await settle();
		observe({ ...status, embedding: { ...status.embedding, files_embedded: 7, state: "failed", files_failed: 3 } });
		expect(progressTimers()).toHaveLength(3);
		action(h.views[0], "close");
		expect(progressTimers()[2].cancelled).toBe(true);
		progressTimers()[2].callback();
		expect(h.pending).toHaveLength(4);
		h.overview.reset();
	});
	test("unchanged loading results back off the poll to a 60 second cap and a change resets it", async () => {
		const scheduled: { callback: () => void; delay: number }[] = [];
		const h = harness({ readDisplay, scheduleRefresh(callback, delay) { scheduled.push({ callback, delay }); return () => {}; } });
		await h.overview.togglePopup(h.ctx);
		const loading = (count: number) => JSON.stringify({ text: "Links restoring", display: { ...indexedOverview(count), loading: true, truncated: true } });
		h.pending[0].response.resolve(result(loading(2))); await settle();
		const poll = async (stdout: string) => {
			scheduled.at(-1)!.callback();
			h.pending.at(-1)!.response.resolve(result(stdout)); await settle();
		};
		for (let index = 0; index < 4; index++) await poll(loading(2));
		expect(scheduled.map(timer => timer.delay)).toEqual([10_000, 20_000, 40_000, 60_000, 60_000]);
		await poll(loading(3));
		expect(scheduled.at(-1)!.delay).toBe(10_000);
		await poll(loading(3));
		expect(scheduled.at(-1)!.delay).toBe(20_000);
		action(h.views[0], "refresh");
		h.pending.at(-1)!.response.resolve(result(loading(3))); await settle();
		expect(scheduled.at(-1)!.delay).toBe(10_000);
		await poll(loading(3));
		expect(scheduled.at(-1)!.delay).toBe(20_000);
		action(h.views[0], "close");
		await h.overview.togglePopup(h.ctx);
		expect(scheduled.at(-1)!.delay).toBe(10_000);
		h.overview.reset();
	});
	test("readiness reads the cached catalog map and progress refreshes it while the popup is closed", async () => {
		const scheduled: { callback: () => void; delay: number }[] = [];
		const h = harness({ readDisplay, readStatusUpdate, readDocSources: async () => [],
			scheduleRefresh(callback, delay) { scheduled.push({ callback, delay }); return () => {}; } });
		let notices = 0;
		h.overview.readiness.subscribe(() => notices++);
		const map = (ready: number) => {
			const value = indexedOverview(4);
			return JSON.stringify({ text: "Map", display: { ...value, nodes: value.nodes.map((node, index) => ({ ...node, indexing: index < ready ? "ready" : "pending" })) } });
		};
		const startup = h.overview.warm(h.ctx);
		expect(h.overview.readiness.read(cwd)).toBeUndefined();
		h.pending[0].response.resolve(result(map(1))); await startup; await settle();
		expect(notices).toBe(1);
		expect(h.overview.readiness.read(cwd)).toMatchObject({ ready: 1, pending: 3 });
		expect(h.overview.readiness.read(path.dirname(cwd))).toMatchObject({ ready: 1 });
		expect(h.overview.readiness.read(path.resolve("unrelated-checkout"))).toBeUndefined();
		const status = { root: cwd, codebase_id: "A", running: false, pending_triggers: 0, last_error: null,
			first_index: { embedding: { job_id: "current" } }, sync_progress: null, watcher: "active", last_job_id: "current",
			embedding: { job_id: "current", state: "running", files_embedded: 1, files_to_embed: 4, files_failed: 0, error: null } };
		const observe = (files_embedded: number) => h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status",
			params: { version: 1, status: { ...status, embedding: { ...status.embedding, files_embedded } } } }, h.ctx);
		observe(1); observe(2);
		expect(h.pending).toHaveLength(1);
		expect(scheduled.map(timer => timer.delay)).toEqual([30_000]);
		scheduled[0].callback();
		expect(h.pending).toHaveLength(2);
		h.pending[1].response.resolve(result(map(2))); await settle();
		expect(notices).toBe(2);
		expect(h.overview.readiness.read(cwd)).toMatchObject({ ready: 2, pending: 2 });
		h.overview.reset();
		expect(notices).toBe(3);
		expect(h.overview.readiness.read(cwd)).toBeUndefined();
	});
});

describe("native observation engine", () => {
	test("clamps observed producer progress and removes invalid snapshots without starting extra work", async () => {
		const h = harness({ readStatusUpdate: params => {
			if (!params || typeof params !== "object" || !("root" in params) || !("progress" in params)) return undefined;
			return { root: String(params.root), indicator: { text: "Observed producer", tone: "accent", symbol: "status.running", progress: Number(params.progress) } };
		} });
		const open = h.overview.open(h.ctx);
		for (const [progress, expected] of [[2, 1], [-1, 0], [0.4, 0.4]]) {
			h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status", params: { root: cwd, progress } }, h.ctx);
			const meter = nodes(h.views[0].describe(native)).find(node => node.k === "meter");
			if (!meter || meter.k !== "meter") throw new Error("Missing producer meter");
			expect(meter.p?.value).toBe(expected);
		}
		h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status", params: { root: cwd, progress: Number.NaN } }, h.ctx);
		expect(nodes(h.views[0].describe(native)).some(node => node.k === "meter")).toBe(false);
		h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status", params: { root: cwd } }, h.ctx);
		expect(content(h.views[0].describe(native))).not.toContain("Observed producer");
		expect(h.pending).toHaveLength(1);
		h.overview.reset(); await open;
	});
	test("a retained completed job cannot fill the live ring after a newer upload", async () => {
		const h = harness({ readStatusUpdate });
		await h.overview.togglePopup(h.ctx);
		const job = { job_id: "old", state: "completed", files_embedded: 10, files_to_embed: 10, files_failed: 0, error: null };
		const status = { root: cwd, codebase_id: "local", running: false, pending_triggers: 0, last_error: null,
			first_index: "ready", sync_progress: null, watcher: "active", last_job_id: "old", embedding: job };
		const observe = (changes: Record<string, unknown>) => {
			h.overview.observe({ server: "semctx", method: "notifications/semctl/sync_status",
				params: { version: 1, status: { ...status, ...changes } } }, h.ctx);
			return nodes(h.views[0].describe(native)).find(node => node.p?.role === "semctl.live.progress-value")?.p?.text;
		};
		try {
			expect(observe({ running: true, sync_progress: { uploading: { uploaded_files: 3, total_files: 3 } } })).toBe("99%");
			expect(observe({})).toBe("—");
			expect(observe({ last_job_id: "new", embedding: { ...job, job_id: "new", state: "running", files_embedded: 0, files_to_embed: 5 } })).toBe("0%");
			expect(observe({ last_job_id: "new", embedding: { ...job, job_id: "new", files_embedded: 5, files_to_embed: 5 } })).toBe("100%");
		} finally { h.overview.reset(); }
	});
	test("popup Overview opens the native analysis surface and keeps catalog work single-flight", async () => {
		const h = harness();
		await h.overview.togglePopup(h.ctx);
		expect(h.pending).toHaveLength(1);
		action(h.views[0], "expand");
		await settle();
		expect(h.views).toHaveLength(2);
		expect(h.pending[1].command).toBe("semctl");
		expect(h.pending[1].args).toEqual(["graph", "--json", "overview", "--"]);
		action(h.views[1], "analyses");
		h.views[1].handleNativeEvent({ type: "activate", key: "analyses", item: "imports" });
		await settle();
		expect(h.pending[2].args).toEqual(["graph", "--json", "imports", "--"]);
		expect(h.pending[1].options?.signal?.aborted).toBe(true);
		const catalog = h.overview.warm(h.ctx);
		expect(h.pending).toHaveLength(3);
		h.overview.reset();
		expect(h.pending[0].options?.signal?.aborted).toBe(true);
		expect(h.pending[2].options?.signal?.aborted).toBe(true);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "late catalog" })));
		await catalog;
	});
	test("appearance edits preserve the live selection without fetching and stop accepting input after reset", async () => {
		const appearance = new GraphAppearanceStore();
		const h = harness({ readDisplay, appearance });
		await h.overview.togglePopup(h.ctx);
		const live = h.views[0];
		h.pending[0].response.resolve(result(JSON.stringify({ text: "Available graph", display: indexedOverview(32) })));
		await h.overview.warm(h.ctx);
		live.handleNativeEvent({ type: "toggle", key: "groups", collapsed: false });
		const group = nodes(live.describe(native)).find(node => node.p?.actions?.click?.startsWith("group:"));
		if (!group?.p?.actions?.click) throw new Error("Missing selectable live graph group");
		action(live, group.p.actions.click);
		action(live, "appearance");
		await settle();
		const settings = h.views[1];
		settings.handleKey(key("right"));
		await appearance.flush();
		expect(appearance.state.value.layout).toBe("force");
		expect(h.pending).toHaveLength(1);
		expect(nodes(live.describe(native)).some(node => node.p?.actions?.click === "clear-group")).toBe(true);
		settings.handleKey(key("tui.select.cancel"));
		await settle();
		expect(nodes(live.describe(native)).some(node => node.p?.actions?.click === "clear-group")).toBe(true);
		action(live, "appearance");
		await settle();
		const reopened = h.views[2], before = appearance.state.value;
		expect(reopened).toBeDefined();
		h.overview.reset();
		reopened.handleKey(key("right"));
		await appearance.flush();
		expect(appearance.state.value).toBe(before);
		expect(h.pending).toHaveLength(1);
	});
	test("unrelated events and repeated unchanged producer observations do not rerender or run graph work", async () => {
		const h = harness({ readStatusUpdate: params => params && typeof params === "object" && "root" in params
			? { root: String(params.root), indicator: { text: "Reported producer state", tone: "accent", symbol: "status.running" } } : undefined });
		await h.overview.togglePopup(h.ctx);
		h.pending[0].response.resolve(result(JSON.stringify({ text: "empty", display: null }))); await settle();
		const before = h.renders;
		for (const event of [
			{ type: "tool_call", toolName: "mcp__other_trace", toolCallId: "other", input: {} },
			{ type: "tool_result", toolCallId: "not-observed" },
			{ type: "turn_start" },
			{ server: "other", method: "notifications/semctl/sync_status", params: {} },
		]) h.overview.observe(event, h.ctx);
		expect(h.renders).toBe(before);
		const update = { server: "semctx", method: "notifications/semctl/sync_status", params: { root: cwd } };
		h.overview.observe(update, h.ctx);
		const reported = h.renders;
		expect(reported).toBeGreaterThan(before);
		h.overview.observe(update, h.ctx);
		h.overview.observe({ ...update, params: { root: path.resolve("unrelated-checkout") } }, h.ctx);
		expect(h.renders).toBe(reported);
		expect(h.pending).toHaveLength(1);
		h.overview.reset();
	});
});

describe("read-only graph argument validation", () => {
	test("rejects unknown operations, wrong arity, controls and invalid line ranges", () => {
		for (const [operation, args] of [
			["index", []], ["source", ["a.ts"]], ["projects", ["extra"]], ["trace", []],
			["trace", ["x\u0000y"]], ["trace", ["x".repeat(4097)]], ["trace", [42]], ["trace", ["   "]],
			["symbol-at-position", ["a.ts", "0"]], ["symbol-at-position", ["a.ts", "4294967296"]],
			["expand", ["a.ts", "3", "2"]],
		] as const) expect(() => graphArguments(operation, args)).toThrow();
		expect(graphArguments("trace", [" name; $(not-shell) "]).args).toEqual(["name; $(not-shell)"]);
		expect(graphArguments("expand", ["a.ts", "1", "4294967295"]).args).toEqual(["a.ts", "1", "4294967295"]);
	});
	test("invalid requests never reach the executor", async () => {
		const host = pendingExecutor(), request = new GraphRequest(host.exec, deps, () => {});
		await request.run(GRAPH_OPERATIONS.find(operation => operation.id === "trace")!, [], cwd, () => cwd);
		expect(host.pending).toHaveLength(0);
		expect(request.state.error).toContain("argument count");
	});
});

function indexedOverview(count: number) {
	return { version: 1, kind: "graph", identity: { codebaseId: "A", name: null, localRoot: cwd, copy: "checkout" },
		title: "Indexed project overview", query: null,
		nodes: Array.from({ length: count }, (_, i) => ({ id: String(i), label: `file-${i}.rs`, detail: null, hit: null, category: "file", path: `file-${i}.rs` })),
		edges: Array.from({ length: Math.max(0, count - 1) }, (_, i) => ({ from: String(i), to: String(i + 1), label: "imports" })),
		roots: count ? ["0"] : [], caveats: ["Complete indexed structure; resolved imports only."], truncated: false };
}
describe("explicit local overview display budgets", () => {
	test("preserves thousands of compact nodes only at the explicit local overview boundary", async () => {
		const value = indexedOverview(3000);
		expect(Buffer.byteLength(JSON.stringify(value))).toBeGreaterThan(32 * 1024);
		expect(readDisplay(value, "overview")).toBeUndefined();
		expect(readDisplay(value, "overview", true)).toBeDefined();
		expect(readDisplay(value, "imports")).toBeUndefined();
		expect(readDisplay(value, "imports", true)).toBeUndefined();
		const observed: { operation: string; localOverview?: boolean }[] = [];
		const request = new GraphRequest(async () => result(JSON.stringify({ text: "3000 indexed files", display: value })), {
			...deps, readDisplay(value, operation, localOverview) { observed.push({ operation, localOverview }); return readDisplay(value, operation, localOverview); },
		}, () => {});
		await request.run(GRAPH_OPERATIONS[0], [], cwd, () => cwd);
		expect(observed).toEqual([{ operation: "overview", localOverview: true }]);
		expect(request.state.display?.kind).toBe("graph");
		expect(request.state.error).toBeUndefined();
		await request.run(projects, [], cwd, () => cwd);
		expect(observed.at(-1)).toEqual({ operation: "list_projects", localOverview: false });
		expect(request.state.display).toBeUndefined();
	});
	test("rejects oversized and corrupt local graphs without weakening ordinary topology validation", () => {
		expect(readDisplay(indexedOverview(12_001), "overview", true)).toBeUndefined();
		const excessiveEdges = indexedOverview(1);
		excessiveEdges.edges = Array.from({ length: 48_001 }, () => ({ from: "0", to: "0", label: "imports" }));
		expect(readDisplay(excessiveEdges, "overview", true)).toBeUndefined();
		const excessiveBytes = { ...indexedOverview(1), nodes: [{ ...indexedOverview(1).nodes[0], detail: "x".repeat(3 * 1024 * 1024) }] };
		expect(readDisplay(excessiveBytes, "overview", true)).toBeUndefined();
		const dangling = indexedOverview(2); dangling.edges[0].to = "absent";
		expect(readDisplay(dangling, "overview", true)).toBeUndefined();
		const duplicate = indexedOverview(2); duplicate.nodes[1].id = "0";
		expect(readDisplay(duplicate, "overview", true)).toBeUndefined();
		for (const path of ["../escape", "/absolute", "C:/absolute", "src//file", "src/./file", "src/\u0000file"]) {
			const corrupt = indexedOverview(1); corrupt.nodes[0].path = path;
			expect(readDisplay(corrupt, "overview", true)).toBeUndefined();
		}
		expect(readDisplay({ ...indexedOverview(1), nodes: [{ ...indexedOverview(1).nodes[0], category: ["file"] }] }, "overview", true)).toBeUndefined();
	});
	test("resolved reference metadata keeps exact evidence and rejects fabricated or malformed bindings", () => {
		const edge = { from: "0", to: "1", label: "references", kind: "reference", symbol: "WireFormat", moniker: "file-1.rs#10" };
		const read = (candidate: unknown) => readDisplay({ ...indexedOverview(2), edges: [candidate] }, "overview", true);
		expect(read(edge)).toBeDefined();
		for (const candidate of [
			{ ...edge, kind: "similarity" }, { ...edge, kind: ["reference"] },
			{ ...edge, symbol: "" }, { ...edge, symbol: ["WireFormat"] },
			{ ...edge, symbol: undefined }, { ...edge, moniker: undefined },
			{ ...edge, moniker: "unsafe\u0000identity" }, { ...edge, symbol: "x".repeat(4097) },
			{ ...edge, kind: "import" }, { ...edge, to: "missing" },
		]) expect(read(candidate)).toBeUndefined();
		const directory = indexedOverview(2);
		directory.nodes[1].category = "directory";
		expect(readDisplay({ ...directory, edges: [edge] }, "overview", true)).toBeUndefined();
		expect(readDisplay(indexedOverview(2), "imports")).toBeDefined();
	});
});
