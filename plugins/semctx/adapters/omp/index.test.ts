import { describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as path from "node:path";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import {
	CODE_TOOL_DESCRIPTION,
	type CodeToolParams,
	type CodeToolRunner,
	parseCodeExecution,
} from "./code-tool";
import { createSemctlHookInvoker, type HookChild, type HookProcessRuntime } from "./hook-process";
import {
	createSemctxExtension,
	extractAdditionalContext,
	type HookInvoker,
	type SemctlHookInput,
} from "./extension";
import type { NativeHost } from "./native-host";

type Handler = (event: Record<string, unknown>, ctx: TestContext) => unknown | Promise<unknown>;

interface TestContext {
	cwd: string;
	sessionManager: { getSessionId(): string };
	agent?: { kind: "main" | "sub" };
	setTimeout(callback: () => void, ms?: number): number;
	clearTimer(timer: number): void;
}

class FakeInvoker implements HookInvoker {
	readonly calls: Array<{ input: SemctlHookInput; timeoutMs: number }> = [];
	shutdownCalled = false;

	constructor(
		private readonly respond: (input: SemctlHookInput) => string | undefined | Promise<string | undefined>,
	) {}

	async invoke(input: SemctlHookInput, _ctx: TestContext, timeoutMs: number) {
		this.calls.push({ input, timeoutMs });
		return await this.respond(input);
	}

	shutdown() {
		this.shutdownCalled = true;
	}
}

const host: NativeHost = {
	surface: () => ({ requestRender() {}, render: view => view as never, overlay: view => view as never, dispose() {} }),
	native: () => true,
	wrap: text => text.split("\n"),
};

function makeHarness(
	invoker: HookInvoker,
	tools = ["mcp__semctx_semctx_code"],
	codeRunner?: CodeToolRunner,
) {
	const handlers = new Map<string, Handler[]>();
	const registeredTools = new Map<string, Record<string, unknown>>();
	const sent: Array<{
		message: Record<string, unknown>;
		options: Record<string, unknown> | undefined;
	}> = [];
	let label: string | undefined;
	const pi = {
		getAllTools() {
			return tools.map(name => ({ name }));
		},
		registerTool(definition: Record<string, unknown>) {
			registeredTools.set(String(definition.name), definition);
		},
		setLabel(value: string) {
			label = value;
		},
		on(event: string, handler: Handler) {
			const registered = handlers.get(event) ?? [];
			registered.push(handler);
			handlers.set(event, registered);
		},
		sendMessage(message: Record<string, unknown>, options?: Record<string, unknown>) {
			sent.push({ message, options });
		},
	} as unknown as ExtensionAPI;
	const ctx: TestContext = {
		cwd: "/repo",
		sessionManager: { getSessionId: () => "session-1" },
		setTimeout: () => 1,
		clearTimer: () => {},
	};

	createSemctxExtension(host, invoker, undefined, codeRunner)(pi);

	const emit = async (event: string, payload: Record<string, unknown> = {}) => {
		let result: unknown;
		for (const handler of handlers.get(event) ?? []) {
			const next = await handler({ type: event, ...payload }, ctx);
			if (next !== undefined) result = next;
		}
		return result;
	};

	return {
		emit,
		handlers,
		registeredTools,
		sent,
		label,
		ctx,
		setTools(names: string[]) {
			tools = names;
		},
		setAgent(kind: "main" | "sub") {
			ctx.agent = { kind };
		},
	};
}

describe("semctx OMP extension", () => {
	test("registers the native code tool and runs it against the session cwd", async () => {
		const runs: Array<{ params: CodeToolParams; cwd: string }> = [];
		const runner: CodeToolRunner = {
			async run(params, cwd) {
				runs.push({ params, cwd });
				return { text: "src/lib.rs\n1: fn run()", isError: false };
			},
		};
		const harness = makeHarness(new FakeInvoker(() => undefined), ["code"], runner);
		const tool = harness.registeredTools.get("code");
		expect(tool).toBeDefined();
		expect(tool?.name).toBe("code");
		expect(tool?.approval).toBe("read");
		expect(tool?.loadMode).toBe("essential");
		expect(String(tool?.description)).toContain("find(...q: (string | RegExp | Places)[]): Places");
		const docPath = path.resolve(import.meta.dir, "../../../../src/mcp/docs/tools/code.md");
		expect(CODE_TOOL_DESCRIPTION.trim()).toBe(fs.readFileSync(docPath, "utf8").trim());

		const execute = tool?.execute as (
			id: string,
			params: CodeToolParams,
			signal: AbortSignal | undefined,
			onUpdate: unknown,
			ctx: TestContext,
		) => Promise<{ content: Array<{ type: string; text: string }>; details: Record<string, unknown> }>;
		const result = await execute("call-1", { js: "find(\"run\")", budget: 1500 }, undefined, undefined, harness.ctx);
		expect(runs).toEqual([{ params: { js: "find(\"run\")", budget: 1500 }, cwd: "/repo" }]);
		expect(result.content).toEqual([{ type: "text", text: "src/lib.rs\n1: fn run()" }]);
		expect(result.details).toEqual({});
	});

	test("parses structured semctl code --json output into text notes and MCP-equivalent details", () => {
		const parsed = parseCodeExecution(
			JSON.stringify({
				text: "## run — 1 (partial graph)\n1: fn run()\n",
				warnings: ["partial graph: providers loading"],
				freshness: {
					state: "current",
					indexedRevision: "abc123",
					graphFresh: false,
				},
				complete: false,
				update_note: "(semctl update available: v0.6.0)",
				metrics: { rounds: 1, lookups: 2, wire_bytes: 512, js_ms: 4, total_ms: 18 },
			}),
		);
		expect(parsed.isError).toBe(false);
		expect(parsed.text).toBe(
			[
				"## run — 1 (partial graph)",
				"1: fn run()",
				"(semctl update available: v0.6.0)",
				"note: partial graph: providers loading",
				"(index freshness: the code graph lags the indexed files — graph results may be stale)",
			].join("\n"),
		);
		expect(parsed.details).toEqual({
			semctlWarnings: ["partial graph: providers loading"],
			semctlFreshness: {
				state: "current",
				indexedRevision: "abc123",
				graphFresh: false,
				complete: false,
			},
			metrics: { rounds: 1, lookups: 2, wire_bytes: 512, js_ms: 4, total_ms: 18 },
		});

		const current = parseCodeExecution(
			JSON.stringify({
				text: "1: fn ok()\n",
				freshness: { state: "current", indexedRevision: "rev-2", graphFresh: true },
				complete: true,
			}),
		);
		expect(current.text).toBe("1: fn ok()");
		expect(current.details).toEqual({
			semctlFreshness: {
				state: "current",
				indexedRevision: "rev-2",
				graphFresh: true,
				complete: true,
			},
		});

		const plain = parseCodeExecution("plain fallback text\n");
		expect(plain).toEqual({ text: "plain fallback text", isError: false });
	});

	test("states on each event how the session calls the mounted tools", async () => {
		const invoker = new FakeInvoker(input => JSON.stringify(input.tools));
		const harness = makeHarness(invoker);
		const marketplace = "mcp__semctx_semctx_";
		const linked = "mcp__semctx_";
		for (const [tools, expected] of [
			[["code"], { mounted: true, prefix: "" }],
			[["code", `${marketplace}code`], { mounted: true, prefix: "" }],
			[[`${linked}code`, `${linked}index_codebase`], { mounted: true, prefix: linked }],
			[[`${marketplace}code`, `${marketplace}index_codebase`], { mounted: true, prefix: marketplace }],
			[[`${marketplace}code`, `${linked}code`], { mounted: true, prefix: linked }],
			[[], { mounted: false }],
			[["mcp__other_code"], { mounted: false }],
		] as const) {
			harness.setTools([...tools]);
			await harness.emit("session_start");
			await harness.emit("before_agent_start", { prompt: "find the parser" });
			await harness.emit("tool_call", { toolName: "grep", input: { pattern: "parser" } });
			expect(invoker.calls.slice(-3).map(call => call.input.tools)).toEqual([expected, expected, expected]);
			expect(harness.sent.at(-1)?.message.content).toBe(JSON.stringify(expected));
		}
	});

	test("forwards native code and MCP calls for compliance", async () => {
		const invoker = new FakeInvoker(() => undefined);
		const harness = makeHarness(invoker, ["mcp__semctx_code"]);
		for (const [toolName, expectedName] of [
			["code", "mcp__semctx_code"],
			["mcp__semctx_code", "mcp__semctx_code"],
			["mcp__semctx_semctx_code", "mcp__semctx_semctx_code"],
		] as const) {
			await harness.emit("tool_call", { toolName, input: { js: "find(\"x\")" } });
			expect(invoker.calls.at(-1)?.input).toMatchObject({
				hook_event_name: "PreToolUse",
				tools: { mounted: true, prefix: "mcp__semctx_" },
				tool_name: expectedName,
				tool_input: { js: "find(\"x\")" },
			});
		}
	});

	test("maps session boundaries and queues hidden orientation", async () => {
		const invoker = new FakeInvoker(() => "repository orientation");
		const harness = makeHarness(invoker);

		await harness.emit("session_start");
		await harness.emit("session_switch", { reason: "resume" });
		await harness.emit("session_branch");
		await harness.emit("session_tree");
		await harness.emit("session_compact");

		expect(harness.label).toBe("semctx");
		expect(invoker.calls.map(call => call.input.source)).toEqual([
			"startup",
			"resume",
			"clear",
			"clear",
			"compact",
		]);
		for (const call of invoker.calls) {
			expect(call.input).toMatchObject({
				host: "omp",
				hook_event_name: "SessionStart",
				cwd: "/repo",
				session_id: "session-1",
			});
		}
		expect(harness.sent).toHaveLength(5);
		expect(harness.sent[0]).toEqual({
			message: {
				customType: "ca.napbat.semctx.orientation",
				content: "repository orientation",
				display: false,
				attribution: "agent",
			},
			options: { deliverAs: "nextTurn" },
		});
	});

	test("injects prompt candidates and returns passive tool context", async () => {
		const responses: Record<string, string> = {
			UserPromptSubmit: "candidate hits",
			PreToolUse: "prefer `code`",
		};
		const invoker = new FakeInvoker(input => responses[input.hook_event_name]);
		const harness = makeHarness(invoker);

		const promptResult = (await harness.emit("before_agent_start", {
			prompt: "where is authentication handled?",
			systemPrompt: [],
		})) as { message: Record<string, unknown> };
		expect(promptResult.message).toMatchObject({
			customType: "ca.napbat.semctx.prompt-context",
			content: "candidate hits",
			display: false,
		});
		const promptCall = invoker.calls[0].input;
		expect(promptCall.prompt).toBe("where is authentication handled?");
		expect(promptCall.prompt_id).toBeString();

		const toolResult = await harness.emit("tool_call", {
			toolCallId: "tool-1",
			toolName: "grep",
			input: { pattern: "authenticate" },
		});
		expect(toolResult).toEqual({
			additionalContext: "prefer `code`",
		});
		const toolCall = invoker.calls[1].input;
		expect(toolCall).toMatchObject({
			host: "omp",
			hook_event_name: "PreToolUse",
			prompt_id: promptCall.prompt_id,
			tool_name: "Grep",
			tool_input: { pattern: "authenticate" },
		});

		expect(harness.handlers.has("context")).toBeFalse();
	});

	test("keeps one prompt id when OMP retries a submission before its first turn", async () => {
		const invoker = new FakeInvoker(() => undefined);
		const harness = makeHarness(invoker);
		const promptIds = async (prompt: string) => {
			await harness.emit("before_agent_start", { prompt, systemPrompt: [] });
			return invoker.calls.at(-1)?.input.prompt_id;
		};

		const first = await promptIds("find the parser");
		expect(await promptIds("find the parser")).toBe(first);
		const other = await promptIds("find the lexer");
		expect(other).not.toBe(first);

		// After a turn starts, the same text is a new submission.
		await harness.emit("turn_start");
		expect(await promptIds("find the lexer")).not.toBe(other);
	});

	test("returns each tool call's passive context independently", async () => {
		const invoker = new FakeInvoker(input => input.tool_name);
		const harness = makeHarness(invoker);
		const [grepResult, globResult] = await Promise.all([
			harness.emit("tool_call", { toolName: "grep", input: { pattern: "needle" } }),
			harness.emit("tool_call", { toolName: "glob", input: { path: "*.rs" } }),
		]);
		expect(grepResult).toEqual({ additionalContext: "Grep" });
		expect(globResult).toEqual({ additionalContext: "Glob" });
		expect(invoker.calls[0].input.prompt_id).toBe(invoker.calls[1].input.prompt_id);
	});

	test("maps OMP search and semctx tools without propagating hook failures", async () => {
		const invoker = new FakeInvoker(() => {
			throw new Error("hook unavailable");
		});
		const harness = makeHarness(invoker);

		for (const [toolName, expected] of [
			["glob", "Glob"],
			["bash", "Bash"],
		] as const) {
			expect(
				await harness.emit("tool_call", {
					toolCallId: toolName,
					toolName,
					input: toolName === "bash" ? { command: "rg needle" } : { path: "**/*.rs" },
				}),
			).toBeUndefined();
			expect(invoker.calls.at(-1)?.input.tool_name).toBe(expected);
		}
		const semctxTool = "mcp__semctx_semctx_code";
		await harness.emit("tool_call", {
			toolCallId: "semctx",
			toolName: semctxTool,
			input: { js: "find(\"authentication\")" },
		});
		expect(invoker.calls.at(-1)?.input).toMatchObject({
			hook_event_name: "PreToolUse",
			tool_name: semctxTool,
			tool_input: { js: "find(\"authentication\")" },
		});

		const callsBeforeRead = invoker.calls.length;
		await harness.emit("tool_call", {
			toolCallId: "read",
			toolName: "read",
			input: { path: "src/main.rs" },
		});
		expect(invoker.calls).toHaveLength(callsBeforeRead);
	});

	test("translates OMP tool inputs to the hook wire shape", async () => {
		const invoker = new FakeInvoker(() => undefined);
		const harness = makeHarness(invoker);
		const sent = async (toolName: string, input: Record<string, unknown>) => {
			await harness.emit("tool_call", { toolName, input });
			const { tool_name, tool_input, cwd } = invoker.calls.at(-1)?.input ?? {};
			return { tool_name, tool_input, cwd };
		};

		expect(await sent("glob", { path: "src/**/*.rs", limit: 5 })).toEqual({
			tool_name: "Glob",
			tool_input: { pattern: "src/**/*.rs" },
			cwd: "/repo",
		});
		expect((await sent("glob", {})).tool_input).toEqual({ pattern: "**/*" });
		expect((await sent("glob", { path: "/" })).tool_input).toEqual({ pattern: "**/*" });
		expect((await sent("glob", { path: "src/**/*.rs; tests/*.rs" })).tool_input).toEqual({
			pattern: "src/**/*.rs;tests/*.rs",
		});

		expect((await sent("grep", { pattern: "fn main", path: "src/main.rs:10-20" })).tool_input).toEqual({
			pattern: "fn main",
			path: "src/main.rs",
		});
		expect((await sent("grep", { pattern: "x", path: "C:\\repo\\lib.rs:5-9,40+3" })).tool_input).toEqual({
			pattern: "x",
			path: "C:\\repo\\lib.rs",
		});
		expect((await sent("grep", { pattern: "x", path: "src; tests" })).tool_input).toEqual({
			pattern: "x",
			path: "src; tests",
		});
		expect(await sent("ast_grep", { pat: "foo($A)", path: "src", lang: "rust" })).toEqual({
			tool_name: "Grep",
			tool_input: { pattern: "foo($A)", path: "src" },
			cwd: "/repo",
		});
		expect(await sent("find", { query: "where tokens refresh", grep_keywords: ["refresh"] })).toEqual({
			tool_name: "Grep",
			tool_input: { pattern: "where tokens refresh" },
			cwd: "/repo",
		});

		expect(await sent("bash", { command: "rg needle", cwd: "crates/core" })).toEqual({
			tool_name: "Bash",
			tool_input: { command: "rg needle", cwd: "crates/core" },
			cwd: path.resolve("/repo", "crates/core"),
		});
		expect((await sent("bash", { command: "rg needle" })).cwd).toBe("/repo");
	});

	test("maps OMP edits and failed reads to post-tool events", async () => {
		const invoker = new FakeInvoker(input => `${input.hook_event_name} note`);
		const harness = makeHarness(invoker);
		const sent = async (toolName: string, input: Record<string, unknown>, isError = false, text = "") => {
			const before = invoker.calls.length;
			const result = await harness.emit("tool_result", {
				toolCallId: "call-1",
				toolName,
				input,
				isError,
				content: [{ type: "text", text }],
			});
			if (invoker.calls.length === before) return undefined;
			const { hook_event_name, tool_name, tool_input, error } = invoker.calls.at(-1)!.input;
			return { hook_event_name, tool_name, tool_input, error, result };
		};

		expect(await sent("read", { path: "lib/ledger.rs:10-20:raw" }, true, "Path 'lib/ledger.rs' not found")).toEqual({
			hook_event_name: "PostToolUseFailure",
			tool_name: "Read",
			tool_input: { file_path: "lib/ledger.rs" },
			error: "Path 'lib/ledger.rs' not found",
			result: { additionalContext: "PostToolUseFailure note" },
		});
		expect(await sent("write", { path: "src/new.rs", content: "fn a() {}" })).toMatchObject({
			hook_event_name: "PostToolUse",
			tool_name: "Write",
			tool_input: { file_path: "src/new.rs" },
			result: { additionalContext: "PostToolUse note" },
		});
		expect(
			await sent("edit", {
				input: "[src/a.rs#1A2B]\nPUT 4.=4:\n+fn a() {}\n[src/b.rs#3C4D]\nPUT >2:\n+fn b() {}\nMV \"src/c d.rs\"",
			}),
		).toMatchObject({
			tool_name: "apply_patch",
			tool_input: {
				command:
					"*** Update File: src/a.rs\nPUT 4.=4:\n+fn a() {}\n*** Update File: src/b.rs\nPUT >2:\n+fn b() {}\n*** Move to: src/c d.rs",
			},
		});
		expect(await sent("edit", { path: "src/a.rs", old_string: "x", new_string: "y" })).toMatchObject({
			tool_name: "Edit",
			tool_input: { file_path: "src/a.rs", new_string: "y" },
		});
		expect(
			await sent("edit", {
				path: "src/a.rs",
				edits: [{ diff: "@@\n-old\n+new" }, { op: "create", diff: "+x" }, { op: "delete" }],
			}),
		).toMatchObject({
			tool_name: "apply_patch",
			tool_input: { command: "*** Update File: src/a.rs\n@@\n-old\n+new\n*** Add File: src/a.rs" },
		});
		expect(await sent("apply_patch", { input: "*** Begin Patch\n*** Add File: x.rs\n+fn x() {}\n*** End Patch" }))
			.toMatchObject({ tool_name: "apply_patch", tool_input: { command: expect.stringContaining("*** Add File: x.rs") } });

		expect(await sent("read", { path: "src/a.rs" })).toBeUndefined();
		expect(await sent("edit", { input: "[src/a.rs#1A2B]\nPUT 1.=1:\n+x" }, true, "stale tag")).toBeUndefined();
		expect(await sent("read", { path: "omp://tools" }, true, "not found")).toBeUndefined();
		expect(await sent("write", { path: "local://notes.md", content: "" })).toBeUndefined();
		expect(await sent("bash", { command: "ls" })).toBeUndefined();
	});

	test("steers a task subagent instead of sending the manual", async () => {
		const invoker = new FakeInvoker(input => `${input.hook_event_name} for ${input.agent_kind}`);
		const harness = makeHarness(invoker);

		harness.setAgent("sub");
		await harness.emit("session_start");
		await harness.emit("session_compact");
		await harness.emit("before_agent_start", { prompt: "list the public functions" });
		harness.setAgent("main");
		await harness.emit("session_start");

		expect(invoker.calls.map(call => [call.input.hook_event_name, call.input.agent_kind, call.timeoutMs])).toEqual([
			["SubagentStart", "sub", 2_000],
			["SessionStart", "sub", 8_000],
			["UserPromptSubmit", "sub", 12_000],
			["SessionStart", "main", 8_000],
		]);
		expect(harness.sent[0].message.content).toBe("SubagentStart for sub");
	});

	test("skips searches of OMP internal and web URLs", async () => {
		const invoker = new FakeInvoker(() => "nudge");
		const harness = makeHarness(invoker);
		for (const [toolName, input] of [
			["grep", { pattern: "session", path: "omp://**/*.md" }],
			["grep", { pattern: "x", path: "src; local://notes" }],
			["grep", { pattern: "x", path: "https://example.com/doc" }],
			["glob", { path: "skill://semctx/**" }],
			["glob", { path: "omp:/tools" }],
			["bash", { command: "rg needle", cwd: "local://scratch" }],
			["ast_grep", { pat: "foo($A)", path: "omp://**/*.md" }],
			["find", { query: "session lifecycle", grep_keywords: [], path: "omp://" }],
		] as const) {
			expect(await harness.emit("tool_call", { toolName, input })).toBeUndefined();
		}
		expect(invoker.calls).toHaveLength(0);

		await harness.emit("tool_call", { toolName: "glob", input: { path: "C:/repo/src/*.rs" } });
		expect(invoker.calls).toHaveLength(1);
	});

	test("shuts down child work with the session", async () => {
		const invoker = new FakeInvoker(() => undefined);
		const harness = makeHarness(invoker);
		await harness.emit("session_shutdown");
		expect(invoker.shutdownCalled).toBeTrue();
	});

	for (const boundary of ["session_switch", "session_shutdown"] as const) {
		for (const event of ["session_start", "before_agent_start", "tool_call"] as const) {
			test(`discards delayed ${event} context after ${boundary}`, async () => {
				const response = Promise.withResolvers<string | undefined>();
				const invoker = new FakeInvoker(input =>
					input.source === "resume" ? "current orientation" : response.promise,
				);
				const harness = makeHarness(invoker);
				const pending = harness.emit(event, {
					prompt: "find the parser",
					toolName: "grep",
					input: { pattern: "parser" },
				});
				await harness.emit(boundary, { reason: "resume" });
				response.resolve("stale context");
				expect(await pending).toBeUndefined();
				expect(harness.sent.map(entry => entry.message.content)).toEqual(
					boundary === "session_switch" ? ["current orientation"] : [],
				);
			});
		}
	}

	test("checks the session generation when it delivers resolved context", async () => {
		const response = Promise.withResolvers<string | undefined>();
		const harness = makeHarness(new FakeInvoker(() => response.promise));
		const pending = harness.emit("before_agent_start", { prompt: "find the parser" });
		response.resolve("stale context");
		// Let the invoker and safeInvoke resolve before the handler resumes.
		await Promise.resolve();
		await Promise.resolve();
		await harness.emit("session_shutdown");
		expect(await pending).toBeUndefined();
	});
});

function makeHookProcess(options: {
	stdinFailure?: "write" | "end";
	writeResult?: Promise<number>;
	endResult?: Promise<number>;
	readFailure?: boolean;
	killFailure?: boolean;
} = {}) {
	const exit = Promise.withResolvers<number>();
	const timers = new Set<() => void>();
	let killed = 0;
	let cancelled = 0;
	let written = "";
	let output: ReadableStreamDefaultController<Uint8Array>;
	const child: HookChild = {
		stdin: {
			write(data) {
				if (options.stdinFailure === "write") throw new Error("stdin write failed");
				written += data;
				return options.writeResult ?? data.length;
			},
			end() {
				if (options.stdinFailure === "end") throw new Error("stdin end failed");
				return options.endResult ?? 0;
			},
		},
		stdout: new ReadableStream<Uint8Array>({
			start(controller) {
				output = controller;
				if (options.readFailure) controller.error(new Error("stdout read failed"));
			},
			cancel() {
				cancelled += 1;
				// A broken stream need not finish cancellation after its process exits.
				return new Promise<void>(() => {});
			},
		}),
		exited: exit.promise,
		kill() {
			killed += 1;
			if (options.killFailure) throw new Error("kill failed");
		},
	};
	const runtime: HookProcessRuntime = {
		spawn: () => child,
		scheduleTimeout(callback) {
			timers.add(callback);
			return () => timers.delete(callback);
		},
	};
	const invoker = createSemctlHookInvoker(runtime);
	const input: SemctlHookInput = {
		host: "omp",
		hook_event_name: "SessionStart",
		cwd: "/repo",
		session_id: "session-1",
	};
	const ctx: TestContext = {
		cwd: "/repo",
		sessionManager: { getSessionId: () => "session-1" },
		setTimeout: () => {
			throw new Error("Host timers are unavailable during shutdown");
		},
		clearTimer: () => {
			throw new Error("Host timers are unavailable during shutdown");
		},
	};
	return {
		invoker,
		timers,
		exit,
		invoke: () => invoker.invoke(input, ctx, 100),
		timeout: () => {
			for (const callback of timers) callback();
		},
		writeOutput(value: string, close = true) {
			output.enqueue(new TextEncoder().encode(value));
			if (close) output.close();
		},
		get killed() {
			return killed;
		},
		get cancelled() {
			return cancelled;
		},
		get written() {
			return written;
		},
	};
}

describe("hook subprocess lifecycle", () => {
	for (const phase of ["writeResult", "endResult"] as const) {
		test(`rejects failed asynchronous stdin ${phase} even after successful output and exit`, async () => {
			const pending = Promise.withResolvers<number>();
			const process = makeHookProcess({ [phase]: pending.promise });
			const result = process.invoke();
			process.writeOutput(JSON.stringify({ hookSpecificOutput: { additionalContext: "incomplete input" } }));
			process.exit.resolve(0);
			pending.reject(new Error("asynchronous stdin failure"));
			expect(await result).toBeUndefined();
			expect(process.killed).toBe(1);
			expect(process.timers.size).toBe(0);
		});
		test(`cancels an unresolved asynchronous stdin ${phase}`, async () => {
			const pending = Promise.withResolvers<number>();
			const process = makeHookProcess({ [phase]: pending.promise });
			const result = process.invoke();
			process.writeOutput(JSON.stringify({ hookSpecificOutput: { additionalContext: "pending input" } }));
			process.exit.resolve(0);
			process.timeout();
			expect(await result).toBeUndefined();
			expect(process.killed).toBe(1);
			expect(process.timers.size).toBe(0);
			pending.resolve(0);
		});
	}
	for (const stdinFailure of ["write", "end"] as const) {
		test(`kills the child when stdin ${stdinFailure} fails`, async () => {
			const process = makeHookProcess({ stdinFailure });
			expect(await process.invoke()).toBeUndefined();
			expect(process.killed).toBe(1);
			expect(process.timers.size).toBe(0);
		});
	}

	test("kills the child when stdout fails", async () => {
		const process = makeHookProcess({ readFailure: true });
		expect(await process.invoke()).toBeUndefined();
		expect(process.killed).toBe(1);
		expect(process.timers.size).toBe(0);
	});

	test("kills the child when its exit promise fails while stdout stays pending", async () => {
		const process = makeHookProcess();
		const result = process.invoke();
		process.exit.reject(new Error("exit failed"));
		expect(await result).toBeUndefined();
		expect(process.killed).toBe(1);
		expect(process.cancelled).toBe(1);
		expect(process.timers.size).toBe(0);
	});

	test("settles on shutdown even when killing the child fails", async () => {
		const process = makeHookProcess({ killFailure: true });
		const result = process.invoke();
		process.invoker.shutdown();
		expect(await result).toBeUndefined();
		expect(process.killed).toBe(1);
		expect(process.cancelled).toBe(1);
		expect(process.timers.size).toBe(0);
	});

	for (const cancel of ["timeout", "shutdown"] as const) {
		test(`settles on ${cancel} when the child and stream cancellation stay pending`, async () => {
			const process = makeHookProcess();
			const result = process.invoke();
			if (cancel === "timeout") process.timeout();
			else process.invoker.shutdown();
			expect(await result).toBeUndefined();
			expect(process.killed).toBe(1);
			expect(process.cancelled).toBe(1);
			expect(process.timers.size).toBe(0);
			process.invoker.shutdown();
			expect(process.killed).toBe(1);
		});
	}

	test("times out when stdout closes but the child stays pending", async () => {
		const process = makeHookProcess();
		const result = process.invoke();
		process.writeOutput("{}");
		process.timeout();
		expect(await result).toBeUndefined();
		expect(process.killed).toBe(1);
	});

	test("times out when the child exits but stdout stays pending", async () => {
		const process = makeHookProcess();
		const result = process.invoke();
		process.exit.resolve(0);
		process.timeout();
		expect(await result).toBeUndefined();
		expect(process.killed).toBe(1);
	});

	test("kills the child when output exceeds the byte limit", async () => {
		const process = makeHookProcess();
		const result = process.invoke();
		process.writeOutput("x".repeat(64 * 1024 + 1), false);
		expect(await result).toBeUndefined();
		expect(process.killed).toBe(1);
		expect(process.cancelled).toBe(1);
		expect(process.timers.size).toBe(0);
	});

	test("returns context after a successful child exit and clears its timeout", async () => {
		const process = makeHookProcess();
		const result = process.invoke();
		process.writeOutput(JSON.stringify({ hookSpecificOutput: { additionalContext: "context" } }));
		process.exit.resolve(0);
		expect(await result).toBe("context");
		expect(JSON.parse(process.written).hook_event_name).toBe("SessionStart");
		expect(process.timers.size).toBe(0);
		process.invoker.shutdown();
		expect(process.killed).toBe(0);
	});
});

describe("hook output parsing", () => {
	test("accepts only non-empty additional context", () => {
		expect(
			extractAdditionalContext(
				JSON.stringify({ hookSpecificOutput: { additionalContext: "candidate context" } }),
			),
		).toBe("candidate context");
		expect(extractAdditionalContext("{}")).toBeUndefined();
		expect(extractAdditionalContext("not-json")).toBeUndefined();
	});
});
