import type { ExtensionAPI, ExtensionContext } from "@oh-my-pi/pi-coding-agent";

/** The self-contained TypeScript/JavaScript DSL manual for the native `code` tool. */
export const CODE_TOOL_DESCRIPTION = `Query this indexed codebase with a short TS/JS REPL program instead of chained text searches and file reads. Batch 3-6 queries or JS filters into one call.

// API (help() prints the full .d.ts)
find(...q: (string | RegExp | Places)[]): Places
  find("send")  find("Client::send")       // exact symbol name
  find("src/net.rs")  find("src/net.rs:80-120")  find("src/net/")  // file, lines, dir
  find(/X-Header|unwrap\\(/)                // literal/regex search
  find("how are retries capped")           // search by meaning, best first
symbols(q: string, opts?: { mode?: "exact"|"prefix"|"substring"|"fuzzy"; kinds?: string[]; in?: string; limit?: number }): Places
search(q: string, opts?: { topK?: number; domains?: string[]; scope?: string; codebases?: string[]; kinds?: string[]; prefer?: "code"|"docs" }): Places
at(path: string, line: number, col?: number): Places
changed(rev?: string): Places
reaches(from: string): string[];  flowsInto(to: string): string[];  flowsBetween(from: string, to: string): Places
repo.{unused,cycles,duplicates,imports,externalLinks,symbolEdges,projects,domains,codebases,status,files,tree,read,grep}
plan.{rename(target, newName, opts?),delete(target, opts?)}  // preview: { applicable, refusals, uncertain, files, diff }

// Places extends Array<Place>; navigation returns chainable Places.
// Place: { name, owner, kind, path, line, end, sig, text, isTest, note? }
.callers(d?) .callees(d?) .refs(ns?) .impls() .members() .parent() .importers() .imports() .tests(d?) .supertypes(d?) .subtypes(d?) .hierarchy(dir?, d?) .callGraph(dir?, d?) .pathTo(target)
.in(...) .not("tests") .kind("fn") .filter(p => ...) .and(x) .minus(x) .or(x) .first(n) .lines() .sigs() .body() .around(n)

// Examples:
find("Client::send"); find("Client::send").callers().not("tests")
find("Handler").impls().not("tests").filter(p => plan.delete(p).applicable).sigs()

Names and relations come from the compiler. "complete" means all of them, so no text re-check; "none" means none.`;

export interface CodeToolParams {
	js: string;
	budget?: number;
	codebase?: string;
}

export interface CodeFreshness {
	state: "current" | "syncing" | "local_sync_failed" | "sync_failed";
	indexedRevision?: string;
	graphFresh?: boolean;
}

export interface CodeMetrics {
	rounds: number;
	lookups: number;
	wire_bytes: number;
	js_ms: number;
	total_ms: number;
}

export interface CodeToolResult {
	text: string;
	isError: boolean;
	details?: Record<string, unknown>;
}

export interface CodeToolRunner {
	run(params: CodeToolParams, cwd: string, signal?: AbortSignal): Promise<CodeToolResult>;
}

const GRAPH_LAGS_FOOTER =
	"(index freshness: the code graph lags the indexed files — graph results may be stale)";

function freshnessFooter(freshness: CodeFreshness | undefined): string | undefined {
	if (!freshness) return undefined;
	switch (freshness.state) {
		case "syncing":
			return "(index freshness: a sync is in progress — results may be incomplete)";
		case "local_sync_failed":
			return "(index freshness: the last local sync FAILED — results may be stale)";
		case "sync_failed":
			return "(index freshness: the last sync FAILED — results may be stale)";
		case "current":
			return freshness.graphFresh === false ? GRAPH_LAGS_FOOTER : undefined;
		default:
			return undefined;
	}
}

function isFreshnessState(value: unknown): value is CodeFreshness["state"] {
	return (
		value === "current" ||
		value === "syncing" ||
		value === "local_sync_failed" ||
		value === "sync_failed"
	);
}

/**
 * Parse JSON output from `semctl code --json -` into rendered text and
 * structured details matching MCP `_meta`. Falls back to raw text when stdout
 * is not a structured execution payload.
 */
export function parseCodeExecution(stdout: string): CodeToolResult {
	try {
		const parsed = JSON.parse(stdout) as Record<string, unknown>;
		if (!parsed || typeof parsed !== "object" || typeof parsed.text !== "string") {
			return { text: stdout.trimEnd(), isError: false };
		}
		const warnings = Array.isArray(parsed.warnings)
			? parsed.warnings.filter((item): item is string => typeof item === "string" && item.length > 0)
			: [];
		const rawFreshness = parsed.freshness as Record<string, unknown> | undefined;
		const freshness: CodeFreshness | undefined =
			rawFreshness && typeof rawFreshness === "object" && isFreshnessState(rawFreshness.state)
				? {
						state: rawFreshness.state,
						...(typeof rawFreshness.indexedRevision === "string"
							? { indexedRevision: rawFreshness.indexedRevision }
							: {}),
						...(typeof rawFreshness.graphFresh === "boolean"
							? { graphFresh: rawFreshness.graphFresh }
							: {}),
					}
				: undefined;
		const updateNote =
			typeof parsed.update_note === "string" && parsed.update_note.length > 0
				? parsed.update_note
				: undefined;
		const footer = freshnessFooter(freshness);

		const parts: string[] = [];
		const body = parsed.text.trimEnd();
		if (body.length > 0) parts.push(body);
		if (updateNote) parts.push(updateNote);
		for (const warning of warnings) parts.push(`note: ${warning}`);
		if (footer) parts.push(footer);

		const semctlFreshness: Record<string, unknown> = {
			...(freshness ?? {}),
			complete: typeof parsed.complete === "boolean" ? parsed.complete : warnings.length === 0 && !footer,
		};
		const details: Record<string, unknown> = { semctlFreshness };
		if (warnings.length > 0) details.semctlWarnings = warnings;
		if (parsed.metrics && typeof parsed.metrics === "object") details.metrics = parsed.metrics;

		return { text: parts.join("\n"), isError: false, details };
	} catch {
		return { text: stdout.trimEnd(), isError: false };
	}
}

/** Default runner that invokes `semctl code --json -` over stdin/stdout. */
export const defaultCodeToolRunner: CodeToolRunner = {
	async run(params, cwd, signal) {
		const args = ["semctl"];
		const codebase = params.codebase?.trim();
		if (codebase) args.push("--codebase", codebase);
		args.push("code");
		if (typeof params.budget === "number" && Number.isFinite(params.budget)) {
			args.push("--budget", String(Math.round(params.budget)));
		}
		args.push("--json", "-");

		const child = Bun.spawn(args, {
			cwd,
			env: process.env,
			stdin: "pipe",
			stdout: "pipe",
			stderr: "pipe",
		});
		const onAbort = () => {
			try {
				child.kill();
			} catch {
				// Best effort cleanup on cancellation.
			}
		};
		signal?.addEventListener("abort", onAbort, { once: true });
		try {
			const stdin = child.stdin;
			const written = Promise.resolve(stdin.write(params.js)).then(() => stdin.end());
			const [stdout, stderr, exitCode] = await Promise.all([
				new Response(child.stdout).text(),
				new Response(child.stderr).text(),
				child.exited,
				written,
			]);
			if (exitCode === 0) return parseCodeExecution(stdout);
			const message = (stderr || stdout || `semctl code exited with status ${exitCode}`).trim();
			return { text: message, isError: true };
		} finally {
			signal?.removeEventListener("abort", onAbort);
		}
	},
};

const PARAM_DOCS = {
	js: "Short read-only TypeScript or JavaScript program to evaluate. Each expression statement prints its result, like a REPL.",
	budget: "Approximate output token cap (clamped to 400..=32000; default 3000).",
	codebase: "Codebase id or indexed local directory path. Omit for the launch repository.",
} as const;

function buildParameters(pi: ExtensionAPI): unknown {
	const zod = (pi as unknown as { zod?: {
		object(shape: Record<string, unknown>): unknown;
		string(): { describe(text: string): unknown; optional(): { describe(text: string): unknown } };
		number(): {
			int?: () => { optional(): { describe(text: string): unknown } };
			optional(): { describe(text: string): unknown };
		};
	} }).zod;
	if (zod && typeof zod.object === "function") {
		const num = zod.number();
		const budgetSchema = typeof num.int === "function" ? num.int() : num;
		return zod.object({
			js: zod.string().describe(PARAM_DOCS.js),
			budget: budgetSchema.optional().describe(PARAM_DOCS.budget),
			codebase: zod.string().optional().describe(PARAM_DOCS.codebase),
		});
	}
	return {
		type: "object",
		properties: {
			js: { type: "string", description: PARAM_DOCS.js },
			budget: { type: "number", description: PARAM_DOCS.budget },
			codebase: { type: "string", description: PARAM_DOCS.codebase },
		},
		required: ["js"],
	};
}

/** Register the native `code` tool when the host API exposes `registerTool`. */
export function registerCodeTool(pi: ExtensionAPI, runner: CodeToolRunner = defaultCodeToolRunner): boolean {
	const register = (pi as unknown as { registerTool?: (definition: Record<string, unknown>) => void }).registerTool;
	if (typeof register !== "function") return false;
	register.call(pi, {
		name: "code",
		label: "code",
		description: CODE_TOOL_DESCRIPTION,
		approval: "read",
		loadMode: "essential",
		parameters: buildParameters(pi),
		async execute(
			_toolCallId: string,
			params: CodeToolParams,
			signal?: AbortSignal,
			_onUpdate?: unknown,
			ctx?: Pick<ExtensionContext, "cwd">,
		) {
			const cwd = ctx?.cwd ?? process.cwd();
			const result = await runner.run(params, cwd, signal);
			if (result.isError) throw new Error(result.text);
			return {
				content: [{ type: "text", text: result.text }],
				details: result.details ?? {},
			};
		},
	});
	return true;
}
