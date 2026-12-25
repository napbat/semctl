// Antigravity (`agy`) host integration tests: plugin conversion and validation,
// camelCase protojson hook round-trip, and live `code` execution over the
// shared daemon.
//
// Gated on SEMCTX_HOST_INTEGRATION=1 and SEMCTX_HOSTS just like `hosts.test.ts`.

import { beforeAll, describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { buildSemctl, type TraceRecord } from "./harness";
import { PLUGIN_ROOT, REPO_ROOT } from "./hosts";

const ENABLED = process.env.SEMCTX_HOST_INTEGRATION === "1";
const SELECTED = process.env.SEMCTX_HOSTS?.split(",")
	.map(id => id.trim())
	.filter(id => id.length > 0);
const AGY_COMMAND = (process.env.SEMCTX_HOST_COMMAND_AGY?.trim() || "agy").split(/\s+/);
const SESSION_TEST_TIMEOUT_MS = 120_000;
const SETUP_TIMEOUT_MS = 600_000;
const SERVER_MANUAL = path.join(REPO_ROOT, "src/mcp/docs/instructions/server.md");

const selected = SELECTED === undefined ? true : SELECTED.includes("agy");
const runnable = Bun.which(AGY_COMMAND[0]) !== null;
const skip = !ENABLED || !selected || (SELECTED === undefined && !runnable);

function cleanEnv(extra: Record<string, string | undefined>): Record<string, string> {
	const merged: Record<string, string | undefined> = { ...process.env };
	for (const key of Object.keys(merged)) {
		if (key.startsWith("ANTIGRAVITY_")) merged[key] = undefined;
	}
	merged.CLAUDE_PLUGIN_ROOT = undefined;
	merged.PLUGIN_ROOT = undefined;
	Object.assign(merged, extra);
	return Object.fromEntries(
		Object.entries(merged).filter((entry): entry is [string, string] => entry[1] !== undefined),
	);
}

function readTrace(file: string): TraceRecord[] {
	if (!fs.existsSync(file)) return [];
	return fs
		.readFileSync(file, "utf8")
		.split("\n")
		.filter(line => line.length > 0)
		.map(line => JSON.parse(line));
}

function writeFixture(file: string): void {
	fs.writeFileSync(
		file,
		JSON.stringify({
			paths: ["src/main.rs"],
			symbols: [
				{
					name: "compute_answer",
					owner: "",
					qual: "compute_answer",
					kind: "fn",
					path: 0,
					line: 1,
					end: 1,
					sig: "pub fn compute_answer() -> i32",
					is_test: false,
					parent: null,
				},
				{
					name: "main",
					owner: "",
					qual: "main",
					kind: "fn",
					path: 0,
					line: 2,
					end: 2,
					sig: "fn main()",
					is_test: false,
					parent: null,
				},
			],
			refs: [[0, 0, 2, 1, false]],
		}),
	);
}

describe.skipIf(skip)("semctx plugin in agy", () => {
	let semctlBinDir: string;

	beforeAll(() => {
		if (Bun.which(AGY_COMMAND[0]) === null) {
			throw new Error(`agy: \`${AGY_COMMAND[0]}\` is not on PATH`);
		}
		semctlBinDir = buildSemctl();
	}, SETUP_TIMEOUT_MS);

	test(
		"converts, lists, validates, and uninstalls the plugin from this checkout",
		() => {
			const root = fs.mkdtempSync(path.join(os.tmpdir(), "semctx-agy-plugin-"));
			try {
				const env = cleanEnv({ HOME: root });
				const install = Bun.spawnSync([...AGY_COMMAND, "plugin", "install", PLUGIN_ROOT], {
					env,
					stdout: "pipe",
					stderr: "pipe",
				});
				expect(install.exitCode, install.stderr.toString() + install.stdout.toString()).toBe(0);

				const installedDir = path.join(root, ".gemini", "config", "plugins", "semctx");
				for (const rel of ["plugin.json", "mcp_config.json", "hooks.json", "skills/codebase-retrieval/SKILL.md"]) {
					expect(fs.existsSync(path.join(installedDir, rel)), `missing ${rel}`).toBeTrue();
				}

				const list = Bun.spawnSync([...AGY_COMMAND, "plugin", "list", "--json"], {
					env,
					stdout: "pipe",
					stderr: "pipe",
				});
				expect(list.exitCode, list.stderr.toString()).toBe(0);
				const plugins = JSON.parse(list.stdout.toString()) as Array<{
					name: string;
					enabled: boolean;
					skills: string[];
					mcpServers: string[];
					hooks: string[];
				}>;
				expect(plugins).toHaveLength(1);
				expect(plugins[0]).toMatchObject({
					name: "semctx",
					enabled: true,
					skills: ["codebase-retrieval"],
					mcpServers: ["semctx"],
					hooks: ["semctx"],
				});

				const validate = Bun.spawnSync([...AGY_COMMAND, "plugin", "validate", "--strict", installedDir], {
					env,
					stdout: "pipe",
					stderr: "pipe",
				});
				expect(validate.exitCode, validate.stderr.toString() + validate.stdout.toString()).toBe(0);
				expect(validate.stdout.toString()).toContain("Validation passed");

				const uninstall = Bun.spawnSync([...AGY_COMMAND, "plugin", "uninstall", "semctx"], {
					env,
					stdout: "pipe",
					stderr: "pipe",
				});
				expect(uninstall.exitCode, uninstall.stderr.toString()).toBe(0);

				const after = Bun.spawnSync([...AGY_COMMAND, "plugin", "list", "--json"], {
					env,
					stdout: "pipe",
					stderr: "pipe",
				});
				expect(JSON.parse(after.stdout.toString())).toEqual([]);
			} finally {
				fs.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
			}
		},
		SESSION_TEST_TIMEOUT_MS,
	);

	test("semctl hook speaks strict protojson on SessionStart and stays silent on tool hooks", () => {
		const root = fs.mkdtempSync(path.join(os.tmpdir(), "semctx-agy-hook-"));
		try {
			const semctl = path.join(semctlBinDir, "semctl");
			const workspace = path.join(root, "workspace");
			const tmpDir = path.join(root, "tmp");
			const tracePath = path.join(root, "trace.jsonl");
			fs.mkdirSync(path.join(workspace, "src"), { recursive: true });
			fs.mkdirSync(tmpDir, { recursive: true });
			fs.writeFileSync(path.join(workspace, "src", "main.rs"), "fn main() {}\n");
			Bun.spawnSync(["git", "init", "--quiet"], { cwd: workspace });

			const hookEnv = cleanEnv({
				PATH: `${semctlBinDir}${path.delimiter}${process.env.PATH ?? ""}`,
				XDG_CONFIG_HOME: path.join(root, "semctl-config"),
				SEMCTX_SERVER: "http://127.0.0.1:9",
				SEMCTX_TOKEN: undefined,
				SEMCTX_HOOK_UPDATE_CHECK: "0",
				SEMCTX_NUDGE_GRACE: "0",
				SEMCTX_HOOK_TRACE: tracePath,
				TMP: tmpDir,
				TEMP: tmpDir,
				TMPDIR: tmpDir,
				ANTIGRAVITY_CONVERSATION_ID: "agy-conv-1",
				PLUGIN_ROOT: path.join(root, "plugin"),
			});

			const runHook = (payload: Record<string, unknown>) =>
				Bun.spawnSync([semctl, "hook"], {
					cwd: workspace,
					env: hookEnv,
					stdin: new TextEncoder().encode(JSON.stringify(payload)),
					stdout: "pipe",
					stderr: "pipe",
				});

			const start = runHook({
				hookEventName: "SessionStart",
				conversationId: "agy-conv-1",
				workspacePaths: [workspace],
				lastUserInput: "find main",
			});
			expect(start.exitCode, start.stderr.toString()).toBe(0);
			const startReply = JSON.parse(start.stdout.toString()) as {
				injectSteps: Array<{ systemMessage: { systemMessage: string } }>;
			};
			expect(startReply.injectSteps).toHaveLength(1);
			const [manualLead] = fs.readFileSync(SERVER_MANUAL, "utf8").split("\n");
			const injected = startReply.injectSteps[0].systemMessage.systemMessage;
			expect(injected).toContain(manualLead);
			expect(injected).toContain("## Tool arguments");
			expect(injected).toContain('{"js": "<program>"');
			expect(injected).toContain("find(...q:");

			// Tool hooks MUST emit nothing on stdout (never `decision: "allow"` or `overwriteResult`).
			const grep = runHook({
				hookEventName: "PreToolUse",
				conversationId: "agy-conv-1",
				cwd: workspace,
				lastUserInput: "find main",
				toolCall: { id: "call-1", name: "grep_search", args: { Query: "main", SearchPath: "src" } },
			});
			expect(grep.exitCode).toBe(0);
			expect(grep.stdout.toString().trim()).toBe("");

			const mcp = runHook({
				hookEventName: "PreToolUse",
				conversationId: "agy-conv-1",
				cwd: workspace,
				lastUserInput: "find main",
				toolCall: {
					id: "call-2",
					name: "call_mcp_tool",
					args: { ServerName: "semctx_semctx", ToolName: "code", Arguments: { js: 'find("main")' } },
				},
			});
			expect(mcp.exitCode).toBe(0);
			expect(mcp.stdout.toString().trim()).toBe("");

			const edit = runHook({
				hookEventName: "PostToolUse",
				conversationId: "agy-conv-1",
				cwd: workspace,
				toolCall: {
					id: "call-3",
					name: "edit_file",
					args: { Path: path.join(workspace, "src", "main.rs"), Replacement: "fn main() {}" },
				},
			});
			expect(edit.exitCode).toBe(0);
			expect(edit.stdout.toString().trim()).toBe("");

			const trace = readTrace(tracePath);
			expect(trace).toEqual([
				expect.objectContaining({ event: "SessionStart", host: "agy", context: true }),
				expect.objectContaining({
					event: "PreToolUse",
					host: "agy",
					tool: "grep_search",
					outcome: "unavailable",
					context: false,
				}),
				expect.objectContaining({
					event: "PreToolUse",
					host: "agy",
					tool: "semctx_semctx/code",
					outcome: "semctx_use",
					context: false,
				}),
				expect.objectContaining({ event: "PostToolUse", host: "agy", tool: "edit_file", context: false }),
			]);
		} finally {
			fs.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
		}
	});

	test(
		"runs SessionStart hook and calls semctx code with js on the first try over the shared daemon",
		() => {
			const root = fs.mkdtempSync(path.join(os.tmpdir(), "semctx-agy-live-"));
			const xdgConfig = path.join(root, "semctl-config");
			const semctl = path.join(semctlBinDir, "semctl");
			const daemonEnv = cleanEnv({
				PATH: `${semctlBinDir}${path.delimiter}${process.env.PATH ?? ""}`,
				XDG_CONFIG_HOME: xdgConfig,
			});
			try {
				// Convert this checkout's plugin into a staging home, then copy it into the workspace.
				const stageHome = path.join(root, "stage-home");
				fs.mkdirSync(stageHome, { recursive: true });
				const install = Bun.spawnSync([...AGY_COMMAND, "plugin", "install", PLUGIN_ROOT], {
					env: cleanEnv({ HOME: stageHome }),
					stdout: "pipe",
					stderr: "pipe",
				});
				expect(install.exitCode, install.stderr.toString()).toBe(0);

				const workspace = path.join(root, "workspace");
				const pluginDir = path.join(workspace, ".agents", "plugins", "semctx");
				fs.mkdirSync(path.join(workspace, "src"), { recursive: true });
				fs.writeFileSync(
					path.join(workspace, "src", "main.rs"),
					'pub fn compute_answer() -> i32 { 42 }\nfn main() { println!("{}", compute_answer()); }\n',
				);
				Bun.spawnSync(["git", "init", "--quiet"], { cwd: workspace });
				fs.cpSync(path.join(stageHome, ".gemini", "config", "plugins", "semctx"), pluginDir, {
					recursive: true,
				});

				const fixturePath = path.join(root, "fixture.json");
				writeFixture(fixturePath);
				const tracePath = path.join(root, "trace.jsonl");
				const tmpDir = path.join(root, "tmp");
				fs.mkdirSync(tmpDir, { recursive: true });

				// Point the workspace plugin's MCP server at the checkout semctl + offline fixture + shared daemon.
				const mcpConfigPath = path.join(pluginDir, "mcp_config.json");
				const mcpConfig = JSON.parse(fs.readFileSync(mcpConfigPath, "utf8")) as {
					mcpServers: Record<string, { command: string; args: string[]; env?: Record<string, string> }>;
				};
				mcpConfig.mcpServers.semctx.command = semctl;
				mcpConfig.mcpServers.semctx.env = {
					XDG_CONFIG_HOME: xdgConfig,
					SEMCTX_CODE_FIXTURE: fixturePath,
					SEMCTX_MCP_DAEMON: "require",
					SEMCTX_MCP_UPDATE_CHECK: "0",
				};
				fs.writeFileSync(mcpConfigPath, JSON.stringify(mcpConfig, null, 2));

				const runEnv = cleanEnv({
					PATH: `${semctlBinDir}${path.delimiter}${process.env.PATH ?? ""}`,
					XDG_CONFIG_HOME: xdgConfig,
					SEMCTX_SERVER: "http://127.0.0.1:9",
					SEMCTX_TOKEN: undefined,
					SEMCTX_HOOK_UPDATE_CHECK: "0",
					SEMCTX_HOOK_TRACE: tracePath,
					TMP: tmpDir,
					TEMP: tmpDir,
					TMPDIR: tmpDir,
				});

				const session = Bun.spawnSync(
					[
						...AGY_COMMAND,
						"--no-server",
						"--dangerously-skip-permissions",
						"--print-timeout",
						"60s",
						"--output-format",
						"stream-json",
						"--model",
						"Gemini Carbon (Low)",
						'--print=Use the semctx MCP tool `code` (not local file tools) to find `compute_answer` and its callers, then reply with its signature and caller name.',
					],
					{
						cwd: workspace,
						env: runEnv,
						stdout: "pipe",
						stderr: "pipe",
					},
				);
				const output = `${session.stdout.toString()}\n${session.stderr.toString()}`;
				expect(session.exitCode, output).toBe(0);

				// SessionStart hook fired and injected the expanded manual + `code` schema.
				const trace = readTrace(tracePath);
				expect(
					trace.some(record => record.event === "SessionStart" && record.host === "agy" && record.context),
					`trace=${JSON.stringify(trace)}\n${output}`,
				).toBeTrue();

				// Verify the model called `semctx_semctx/code` with `"js"` on the very first MCP call
				// and that it succeeded without error (no schema-guessing retry!).
				const streamLines = session.stdout
					.toString()
					.split("\n")
					.filter(line => line.trim().length > 0)
					.map(
						line =>
							JSON.parse(line) as {
								event?: string;
								step_update?: {
									state?: string;
									step_type?: string;
									tool_name?: string;
									tool_info?: {
										parameters?: {
											ServerName?: string;
											ToolName?: string;
											Arguments?: Record<string, unknown>;
										};
										output?: string;
										error?: unknown;
									};
								};
							},
					);
				const mcpDoneSteps = streamLines.filter(
					line =>
						line.event === "step_update" &&
						line.step_update?.step_type === "tool" &&
						line.step_update?.tool_name === "call_mcp_tool" &&
						(line.step_update?.state === "DONE" || line.step_update?.state === "ERROR"),
				);
				expect(mcpDoneSteps.length, output).toBeGreaterThanOrEqual(1);
				const firstStep = mcpDoneSteps[0].step_update!;
				expect(firstStep.state, output).toBe("DONE");
				expect(firstStep.tool_info?.error, output).toBeUndefined();
				expect(firstStep.tool_info?.parameters?.ServerName, output).toContain("semctx");
				expect(firstStep.tool_info?.parameters?.ToolName, output).toBe("code");
				expect(typeof firstStep.tool_info?.parameters?.Arguments?.js, output).toBe("string");
				expect(firstStep.tool_info?.output ?? "", output).toContain("compute_answer");

				// Final response includes both the declaration signature and caller from the fixture.
				expect(output).toContain("compute_answer");
				expect(output).toContain("main");

				// Shared daemon served the MCP session cleanly.
				const status = Bun.spawnSync([semctl, "daemon", "status"], {
					env: daemonEnv,
					stdout: "pipe",
					stderr: "pipe",
				});
				expect(status.exitCode, status.stderr.toString() + status.stdout.toString()).toBe(0);
				expect(status.stdout.toString()).toMatch(/version \S+\npid \d+/);
			} finally {
				Bun.spawnSync([semctl, "daemon", "stop"], { env: daemonEnv, stdout: "pipe", stderr: "pipe" });
				fs.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
			}
		},
		SESSION_TEST_TIMEOUT_MS,
	);
});
