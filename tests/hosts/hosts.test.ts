// Host integration tests: each scenario runs in every supported coding-agent
// host with the semctx plugin from this checkout and the real `semctl`.
//
// The tests are slow and need the host CLIs, Cargo, and Git, so they run only
// when SEMCTX_HOST_INTEGRATION=1. CI does not run them. SEMCTX_HOSTS selects
// hosts (for example `omp,claude`); a selected host that cannot run fails
// instead of skipping. See the README Development section.

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as path from "node:path";
import { HostSuite, type HostSession, hostCommand } from "./harness";
import { HOST_ADAPTERS, REPO_ROOT, type SearchIntent } from "./hosts";

const ENABLED = process.env.SEMCTX_HOST_INTEGRATION === "1";
const SELECTED = process.env.SEMCTX_HOSTS?.split(",")
	.map(id => id.trim())
	.filter(id => id.length > 0);
const SESSION_TEST_TIMEOUT_MS = 120_000;
const SETUP_TIMEOUT_MS = 600_000;

const SERVER_MANUAL = path.join(REPO_ROOT, "src/mcp/docs/instructions/server.md");

/** The `semctl hook` outcome each intent must reach, or `null` for no reminder decision. */
const EXPECTED_OUTCOME: Record<SearchIntent, string | null> = {
	// Grace 0 makes a reminder due. Offline semctl reports it as unavailable.
	"broad-search": "unavailable",
	"single-file-search": "single_file",
	"subdirectory-shell-search": "single_file",
	"internal-url-search": null,
	"non-search": null,
};

function toolDecisions(session: HostSession): string[] {
	return session.trace
		.filter(record => record.event === "PreToolUse")
		.map(record => record.outcome ?? "")
		.filter(outcome => outcome !== "not_search");
}

/** Extract the tool result payload returned to the model for `call_semctx_0`. */
function toolResultText(wire: "openai-chat" | "anthropic-messages" | "openai-responses", rawRequest: string): string {
	const request = JSON.parse(rawRequest);
	if (wire === "openai-chat") {
		const results = (request.messages ?? []).filter(
			(message: { role?: string; tool_call_id?: string }) =>
				message.role === "tool" && message.tool_call_id === "call_semctx_0",
		);
		return results.map((message: { content: unknown }) => JSON.stringify(message.content)).join("\n");
	}
	if (wire === "anthropic-messages") {
		const blocks: unknown[] = [];
		for (const message of request.messages ?? []) {
			if (message.role !== "user" || !Array.isArray(message.content)) continue;
			for (const block of message.content) {
				if (block.type === "tool_result" && block.tool_use_id === "call_semctx_0") blocks.push(block.content);
			}
		}
		return blocks.map(content => JSON.stringify(content)).join("\n");
	}
	const outputs = (request.input ?? []).filter(
		(item: { type?: string; call_id?: string }) =>
			item.type === "function_call_output" && item.call_id === "call_semctx_0",
	);
	return outputs
		.map((item: { output: unknown }) =>
			typeof item.output === "string" ? item.output : JSON.stringify(item.output ?? ""),
		)
		.join("\n");
}

for (const adapter of HOST_ADAPTERS) {
	const selected = SELECTED === undefined ? true : SELECTED.includes(adapter.id);
	const runnable = Bun.which(hostCommand(adapter)[0]) !== null;
	// Without SEMCTX_HOSTS, a host whose CLI is missing is skipped. With it, a
	// selected host always runs, so a missing CLI fails loudly.
	const skip = !ENABLED || !selected || (SELECTED === undefined && !runnable);

	describe.skipIf(skip)(`semctx plugin in ${adapter.id}`, () => {
		let suite: HostSuite;

		beforeAll(() => {
			suite = HostSuite.start(adapter);
		}, SETUP_TIMEOUT_MS);

		afterAll(() => {
			suite?.stop();
		});

		test(
			"session start delivers the semctl manual and a broad search reaches a reminder decision",
			async () => {
				const toolCall = adapter.toolCall("broad-search");
				if (toolCall === undefined) throw new Error(`${adapter.id} must map broad-search`);
				const session = await suite.run("list the rust files", [{ toolCall }, { text: "done" }]);
				expect(session.exitCode, session.output).toBe(0);

				const events = session.trace.map(record => record.event);
				expect(events).toContain("SessionStart");
				expect(events).toContain("UserPromptSubmit");
				for (const record of session.trace) expect(record.host).toBe(adapter.hookHost);
				// OMP can mount MCP after session_start. The prompt hook must
				// restore the manual before the first model request in that case.
				expect(
					session.trace.some(
						record => ["SessionStart", "UserPromptSubmit"].includes(record.event) && record.context,
					),
				).toBeTrue();
				expect(toolDecisions(session)).toEqual(["unavailable"]);

				const [manualLead] = fs.readFileSync(SERVER_MANUAL, "utf8").split("\n");
				expect(session.requests.length).toBeGreaterThanOrEqual(2);
				expect(session.requests[0]).toContain(JSON.stringify(manualLead).slice(1, -1));
			},
			SESSION_TEST_TIMEOUT_MS,
		);

		test(
			"exposes the code tool surface without legacy tools and executes code end to end",
			async () => {
				const session = await suite.run("find main in this repository", [
					{ toolCall: adapter.codeToolCall('find("main")') },
					{ text: "done" },
				]);
				expect(session.exitCode, session.output).toBe(0);
				expect(session.requests.length, session.output).toBeGreaterThanOrEqual(2);

				// Every host records PreToolUse compliance on its semctx code tool name.
				const compliance = session.trace.filter(
					record => record.event === "PreToolUse" && record.tool === adapter.codeComplianceTool,
				);
				expect(compliance, session.output).toHaveLength(1);
				expect(compliance[0]).toMatchObject({ host: adapter.hookHost, outcome: "semctx_use" });

				// No legacy MCP tool names may leak into any host's first request.
				for (const legacy of ["search_code", "find_symbol", "find_references", "get_file"]) {
					expect(session.requests[0], session.output).not.toContain(legacy);
				}

				const firstRequest = JSON.parse(session.requests[0]);
				if (adapter.id === "omp") {
					// The OMP extension registers `code` directly with loadMode: "essential",
					// so `code` is in the initial tool list and MCP omits duplicate `code`.
					const names: string[] = firstRequest.tools.map((tool: { function: { name: string } }) => tool.function.name);
					expect(names, session.output).toContain("code");
					expect(names, session.output).not.toContain("mcp__semctx_code");
					expect(session.requests[0], session.output).not.toContain("mcp__semctx_code");

					const events = session.stdout
						.split("\n")
						.filter(line => line.trim().length > 0)
						.map(line => JSON.parse(line));
					const completed = events.filter(event => event.type === "tool_execution_end" && event.toolName === "code");
					expect(completed, session.output).toHaveLength(1);
					const [call] = completed;
					expect(call.isError, session.output).toBeTrue();
					const errorBlocks = call.result.content as Array<{ type: string; text: string }>;
					expect(errorBlocks.length, session.output).toBeGreaterThan(0);
					const nextResult = toolResultText(adapter.wire, session.requests[1]);
					for (const block of errorBlocks) {
						expect(block.type).toBe("text");
						expect(block.text.trim().length).toBeGreaterThan(0);
						expect(nextResult, session.output).toContain(JSON.stringify(block.text).slice(1, -1));
					}
				} else if (adapter.id === "claude") {
					// On an unindexed offline checkout, Claude keeps MCP schemas deferred
					// until ToolSearch (saving context) and registers exactly the tools of
					// the server in its `init` event tools list.
					const events = session.stdout
						.split("\n")
						.filter(line => line.trim().length > 0)
						.map(line => JSON.parse(line) as { type?: string; subtype?: string; tools?: string[] });
					const init = events.find(event => event.type === "system" && event.subtype === "init");
					expect(init, session.output).toBeDefined();
					const semctxTools = (init?.tools ?? [])
						.filter(name => name.startsWith("mcp__plugin_semctx_semctx__"))
						.sort();
					expect(semctxTools, session.output).toEqual([
						"mcp__plugin_semctx_semctx__code",
						"mcp__plugin_semctx_semctx__index_codebase",
						"mcp__plugin_semctx_semctx__refactor",
					]);
				} else if (adapter.id === "codex") {
					// Codex exposes MCP tools under a `type: "namespace"` container (`mcp__semctx`).
					const ns = firstRequest.tools.find(
						(tool: { type?: string; name?: string }) => tool.type === "namespace" && tool.name === "mcp__semctx",
					);
					expect(ns, session.output).toBeDefined();
					const nsNames = ns.tools.map((tool: { name: string }) => tool.name).sort();
					expect(nsNames, session.output).toEqual(["code", "index_codebase", "refactor"]);
					const codeTool = ns.tools.find((tool: { name: string }) => tool.name === "code");
					expect(codeTool.description, session.output).toContain("find(...q:");
					expect(codeTool.parameters.properties.js, session.output).toBeDefined();
				}

				// The temporary workspace is unindexed (and offline on omp/claude), so
				// real `semctl` executes and returns a structured `code failed:` result.
				const resultText = toolResultText(adapter.wire, session.requests[1]);
				expect(resultText, session.output).toContain("code failed:");
			},
			SESSION_TEST_TIMEOUT_MS,
		);

		for (const intent of Object.keys(EXPECTED_OUTCOME) as SearchIntent[]) {
			if (intent === "broad-search") continue;
			const toolCall = adapter.toolCall(intent);
			test.skipIf(toolCall === undefined)(
				`${intent} reaches the expected hook decision`,
				async () => {
					if (toolCall === undefined) return;
					const session = await suite.run("search the code", [{ toolCall }, { text: "done" }]);
					expect(session.exitCode, session.output).toBe(0);
					// The SessionStart record proves the plugin hooks were active, and a
					// second model request proves the host ran the scripted call. Then
					// an absent decision cannot come from an unloaded plugin or a
					// rejected call.
					expect(session.trace.map(record => record.event), session.output).toContain("SessionStart");
					expect(session.requests.length, session.output).toBeGreaterThanOrEqual(2);
					const expected = EXPECTED_OUTCOME[intent];
					expect(toolDecisions(session)).toEqual(expected === null ? [] : [expected]);
				},
				SESSION_TEST_TIMEOUT_MS,
			);
		}
	});
}
