import { describe, expect, test } from "bun:test";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import { InspectorCard, SemctlInspector, type InspectorResult } from "./inspector";
import { installMcpPresentation } from "./mcp-presentation";
import type { NativeHost } from "./native-host";
import type { DescribeContext } from "./native-node";

interface Options { readonly expanded: boolean; readonly isPartial: boolean }
type Render = (result: InspectorResult, options: Options) => unknown;
const options: Options = { expanded: false, isPartial: false };
const cx: DescribeContext = { dark: true, reduceMotion: false, supports: () => true, feature: () => false };
const stockRender: Render = () => "stock card";
/** The forms of the stock hook on OMP's MCP tool prototype: absent, a method, or an accessor. */
const STOCK = [undefined, "method", "accessor"] as const;

/** A stand-in for OMP's `MCPTool`: identity and policy on the instance, behavior on the prototype. */
function toolClass(stock?: (typeof STOCK)[number]) {
	class StockTool {
		name = "mcp__semctx_search_codebase";
		label = "stock label";
		description = "stock description";
		parameters = { type: "object" };
		readonly approval = "write";
		loadMode = "discoverable";
		mcpReadOnlyHint = true;
		calls = 0;
		// The result hook is a prototype member, so the instance declares no own property for it.
		declare readonly renderResult?: Render;
		constructor(public mcpServerName = "semctx", public mcpToolName = "search_codebase") {}
		formatApprovalDetails() { return this.label; }
		async execute() {
			this.calls++;
			return { content: [{ type: "text", text: this.label }] };
		}
		renderCall() { return { render: () => [this.label] }; }
	}
	if (stock === "method") Object.defineProperty(StockTool.prototype, "renderResult", { value: stockRender, writable: true, configurable: true });
	// The accessor gives the stock hook only to the tool instance that reads it.
	if (stock === "accessor") Object.defineProperty(StockTool.prototype, "renderResult", {
		get(this: unknown) { return this instanceof StockTool ? stockRender : undefined; }, configurable: true,
	});
	return StockTool;
}
function host(native: () => boolean = () => true): Pick<NativeHost, "native" | "surface"> {
	return { native, surface: () => ({ requestRender: () => {}, render: view => view as never, overlay: view => view as never, dispose: () => {} }) };
}
function session() {
	const shutdown: (() => void)[] = [];
	const pi = { on(event: string, handler: () => void) { if (event === "session_shutdown") shutdown.push(handler); } } as unknown as ExtensionAPI;
	return { pi, shutdown, close() { for (const callback of shutdown) callback(); } };
}
function display() {
	return { version: 1, kind: "search", query: "query", indexWarning: null, hits: [{
		path: "src/main.ts", symbol: "main", qualifiedName: "main", language: "typescript", kind: "function", score: 2,
		range: null, nameRange: null, chunk: { lineStart: 1, lineEnd: 1, byteStart: 0, byteEnd: 18 }, snippet: "function main() {}",
		snippetStartLine: 1, snippetEndLine: 1, snippetStartByte: null, snippetEndByte: null,
		codebaseId: "cb", binding: { state: "not-probed", reason: null },
	}], identity: { codebaseId: "cb", name: null, localRoot: null, copy: "canonical" } };
}
function result(server = "semctx", details: Record<string, unknown> = {}): InspectorResult {
	return { content: [{ type: "text", text: "unchanged producer output" }], details: {
		serverName: server, mcpToolName: "search_codebase", mcpMeta: { semctlDisplay: display() }, ...details,
	} };
}
function card(render: Render | undefined, value = result(), state = options): InspectorCard {
	const rendered = render?.(value, state);
	if (!(rendered instanceof InspectorCard)) throw new Error("Missing semctl result card");
	return rendered;
}

describe("MCP result card hook", () => {
	test("only the result hook changes; execution, call rendering, identity, schema and approval stay stock", async () => {
		const Tool = toolClass(), tool = new Tool(), s = session();
		const prototype = Object.getOwnPropertyDescriptors(Tool.prototype), own = Object.getOwnPropertyDescriptors(tool);
		installMcpPresentation(s.pi, Tool.prototype, host());
		const installed = Object.getOwnPropertyDescriptors(Tool.prototype);
		expect(Object.keys(installed).sort()).toEqual([...Object.keys(prototype), "renderResult"].sort());
		for (const key of Object.keys(prototype)) expect(installed[key]).toEqual(prototype[key]);
		expect(Object.getOwnPropertyDescriptors(tool)).toEqual(own);
		expect(tool.formatApprovalDetails()).toBe("stock label");
		expect(tool.renderCall().render()).toEqual(["stock label"]);
		const value = result(), before = JSON.stringify(value);
		expect(card(tool.renderResult, value).view).toBeInstanceOf(SemctlInspector);
		expect(JSON.stringify(value)).toBe(before);
		expect(tool.calls).toBe(0);
		expect((await tool.execute()).content).toEqual([{ type: "text", text: "stock label" }]);
		expect(tool.calls).toBe(1);
		s.close();
		expect(Object.getOwnPropertyDescriptors(Tool.prototype)).toEqual(prototype);
	});
	test("raw identity matching excludes lookalikes and unsupported operations", () => {
		for (const stock of STOCK) {
			const Tool = toolClass(stock), s = session(), original = stock ? stockRender : undefined;
			const tools = [new Tool("semctx"), new Tool("semctx:semctx"), new Tool("semctx-other"), new Tool("other:semctx"),
				new Tool("Semctx"), new Tool("semctx", "not_supported"), new Tool("semctx", "searchCodebase")];
			installMcpPresentation(s.pi, Tool.prototype, host());
			for (const tool of tools.slice(0, 2)) expect(card(tool.renderResult, result(tool.mcpServerName)).view).toBeInstanceOf(SemctlInspector);
			for (const tool of tools.slice(2)) expect(tool.renderResult).toBe(original);
			s.close();
		}
	});
	test("plain terminals keep the stock MCP card", () => {
		let tern = false;
		for (const stock of STOCK) {
			const Tool = toolClass(stock), tool = new Tool(), s = session(), original = stock ? stockRender : undefined;
			tern = false;
			installMcpPresentation(s.pi, Tool.prototype, host(() => tern));
			expect(tool.renderResult).toBe(original);
			tern = true;
			expect(card(tool.renderResult).view).toBeInstanceOf(SemctlInspector);
			tern = false;
			expect(tool.renderResult).toBe(original);
			s.close();
		}
	});
	test("errors, partial results and malformed carriers leave OMP's generic card", () => {
		const Tool = toolClass(), tool = new Tool(), s = session();
		installMcpPresentation(s.pi, Tool.prototype, host());
		const render = tool.renderResult;
		const cases: [InspectorResult, Options][] = [
			[{ content: [] }, options],
			[{ content: [], details: {} }, options],
			[{ ...result(), isError: true }, options],
			[result("semctx", { isError: true }), options],
			[result("unrelated"), options],
			[result("semctx", { mcpToolName: "read_source" }), options],
			[result("semctx", { mcpMeta: { semctlDisplay: { version: 99 } } }), options],
			[result("semctx", { mcpMeta: { semctlDisplay: display(), semctlWarnings: [42] } }), options],
			[result(), { ...options, isPartial: true }],
		];
		for (const [value, state] of cases) expect(render?.(value, state)).toBeUndefined();
		expect(card(render).view).toBeInstanceOf(SemctlInspector);
		s.close();
	});
	test("shared sessions install once and restore the exact original hook after the final owner shuts down", () => {
		for (const stock of STOCK) {
			const Tool = toolClass(stock), tool = new Tool(), a = session(), b = session();
			const original = Object.getOwnPropertyDescriptor(Tool.prototype, "renderResult");
			installMcpPresentation(a.pi, Tool.prototype, host());
			const installed = Object.getOwnPropertyDescriptor(Tool.prototype, "renderResult"), render = tool.renderResult;
			installMcpPresentation(a.pi, Tool.prototype, host());
			installMcpPresentation(b.pi, Tool.prototype, host());
			expect(a.shutdown).toHaveLength(1);
			expect(b.shutdown).toHaveLength(1);
			expect(Object.getOwnPropertyDescriptor(Tool.prototype, "renderResult")).toEqual(installed);
			expect(tool.renderResult).toBe(render);
			a.close();
			expect(Object.getOwnPropertyDescriptor(Tool.prototype, "renderResult")).toEqual(installed);
			expect(tool.renderResult).toBe(render);
			b.close();
			expect(Object.getOwnPropertyDescriptor(Tool.prototype, "renderResult")).toEqual(original);
			expect(Object.hasOwn(Tool.prototype, "renderResult")).toBe(stock !== undefined);
			// A later session installs again. The shutdown of an earlier session does not remove it.
			const c = session();
			installMcpPresentation(c.pi, Tool.prototype, host());
			a.close(); b.close();
			expect(card(tool.renderResult).view).toBeInstanceOf(SemctlInspector);
			c.close();
			expect(Object.getOwnPropertyDescriptor(Tool.prototype, "renderResult")).toEqual(original);
		}
	});
	test("cleanup leaves a hook that another party replaced after install", () => {
		const Tool = toolClass(), tool = new Tool(), s = session();
		installMcpPresentation(s.pi, Tool.prototype, host());
		const external: Render = () => "external card";
		const replaced = { value: external, writable: true, enumerable: false, configurable: true };
		Object.defineProperty(Tool.prototype, "renderResult", replaced);
		s.close();
		expect(Object.getOwnPropertyDescriptor(Tool.prototype, "renderResult")).toEqual(replaced);
		expect(tool.renderResult).toBe(external);
	});
	test("tool wrappers created before or after install read the live hook", () => {
		const Tool = toolClass(), tool = new Tool(), s = session();
		// OMP mounts a tool behind a wrapper that forwards each member through a getter.
		const wrap = (target: { readonly renderResult?: Render }) => ({ get renderResult() { return target.renderResult; } });
		const early = wrap(tool);
		expect(early.renderResult).toBeUndefined();
		installMcpPresentation(s.pi, Tool.prototype, host());
		const late = wrap(tool), value = result();
		expect(late.renderResult).toBe(tool.renderResult);
		expect(early.renderResult).toBe(tool.renderResult);
		expect(card(late.renderResult, value).view).toBe(card(early.renderResult, value).view);
		s.close();
		expect(early.renderResult).toBeUndefined();
		expect(late.renderResult).toBeUndefined();
	});
	test("repeated hook reads retain the card state of the same tool and result details", () => {
		const Tool = toolClass(), tool = new Tool(), s = session();
		installMcpPresentation(s.pi, Tool.prototype, host());
		const value = result(), first = card(tool.renderResult, value);
		expect(JSON.stringify(first.view.describe(cx))).not.toContain('"k":"code"');
		first.view.handleNativeEvent({ type: "action", key: "hit-0", act: "hit:0", mods: [] });
		const opened = JSON.stringify(first.view.describe(cx));
		expect(opened).toContain('"k":"code"');
		expect(tool.renderResult).toBe(tool.renderResult);
		const again = card(tool.renderResult, value);
		expect(again.view).toBe(first.view);
		expect(JSON.stringify(again.view.describe(cx))).toBe(opened);
		expect(card(tool.renderResult, result()).view).not.toBe(first.view);
		s.close();
	});
});
