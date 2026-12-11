import { type HookToolCall, isObject, URL_PATH } from "./tool-input";

/**
 * The post-tool events of the hook wire contract. `semctl hook` names the
 * callers of edited declarations after an edit, and names the indexed file
 * after a read of a missing path.
 */
export type PostToolEventName = "PostToolUse" | "PostToolUseFailure";

export interface PostToolCall extends HookToolCall {
	hook_event_name: PostToolEventName;
	/** The error text of a failed call. */
	error?: string;
}

/** The OMP tool result that the adapter maps. */
export interface OmpToolResult {
	toolName: string;
	input: unknown;
	isError?: boolean;
	content?: unknown;
}

// An OMP read takes trailing selectors: line ranges (`:50-80`, `:5-16,960-973`,
// `:-60`, `:50+150`) and `:raw`, in either order.
const READ_SELECTORS = /(?::(?:raw|[\d,+-]*\d[\d,+-]*-?))+$/;
// A hashline section header: `[PATH#TAG]` with a four-hex snapshot tag.
const HASHLINE_FILE = /^\[(.+)#[0-9A-Fa-f]{4}\]$/;
// A hashline move: `MV DEST`, with the destination quoted when it has spaces.
const HASHLINE_MOVE = /^MV\s+(.+)$/;

/** The text blocks of a tool result, joined. */
function resultText(content: unknown): string {
	if (!Array.isArray(content)) return "";
	return content
		.filter(isObject)
		.map(block => (block.type === "text" && typeof block.text === "string" ? block.text : ""))
		.filter(text => text.length > 0)
		.join("\n");
}

/**
 * A hashline payload as an `apply_patch` patch: each `[PATH#TAG]` section
 * becomes `*** Update File: PATH`, and `MV DEST` becomes `*** Move to: DEST`.
 * Body rows keep their `+TEXT` form. Every other row (`PUT`/`CUT` headers,
 * patch envelopes) ends a run of added lines.
 */
export function hashlinePatch(payload: string): string {
	return payload
		.split(/\r?\n/)
		.map(line => {
			const file = HASHLINE_FILE.exec(line);
			if (file) return `*** Update File: ${file[1]}`;
			const move = HASHLINE_MOVE.exec(line);
			if (move) return `*** Move to: ${move[1].trim().replace(/^(["'])(.*)\1$/, "$2")}`;
			return line;
		})
		.join("\n");
}

/** The `edits` of the OMP `patch` edit mode, all on one `path`, as an `apply_patch` patch. */
function patchModePatch(file: string, edits: unknown[]): string {
	const lines: string[] = [];
	for (const edit of edits.filter(isObject)) {
		if (edit.op === "delete") continue;
		lines.push(edit.op === "create" ? `*** Add File: ${file}` : `*** Update File: ${file}`);
		if (typeof edit.rename === "string" && edit.rename.trim().length > 0) {
			lines.push(`*** Move to: ${edit.rename.trim()}`);
		}
		if (edit.op !== "create" && typeof edit.diff === "string") lines.push(...edit.diff.split(/\r?\n/));
	}
	return lines.join("\n");
}

const applyPatch = (command: string, cwd: string): PostToolCall => ({
	hook_event_name: "PostToolUse",
	tool_name: "apply_patch",
	tool_input: { command },
	cwd,
});

/**
 * A successful OMP edit as the wire contract's edit call. `write` is a whole
 * file write. `edit` carries a hashline or `apply_patch` payload in `input`,
 * the `replace` mode's `path` and `new_string`, or the `patch` mode's `path`
 * and `edits`. Every patch form reaches Rust as one `apply_patch` patch.
 */
function editCall(toolName: string, input: Record<string, unknown>, cwd: string): PostToolCall | undefined {
	const file = typeof input.path === "string" ? input.path.trim() : "";
	switch (toolName) {
		case "write":
			if (file.length === 0 || URL_PATH.test(file)) return undefined;
			return { hook_event_name: "PostToolUse", tool_name: "Write", tool_input: { file_path: file }, cwd };
		case "edit":
			if (typeof input.input === "string") return applyPatch(hashlinePatch(input.input), cwd);
			if (file.length === 0 || URL_PATH.test(file)) return undefined;
			if (typeof input.new_string === "string") {
				return {
					hook_event_name: "PostToolUse",
					tool_name: "Edit",
					tool_input: { file_path: file, new_string: input.new_string },
					cwd,
				};
			}
			if (Array.isArray(input.edits)) return applyPatch(patchModePatch(file, input.edits), cwd);
			return undefined;
		case "apply_patch":
			return typeof input.input === "string" ? applyPatch(input.input, cwd) : undefined;
		default:
			return undefined;
	}
}

/** A failed OMP `read` of a repository path, as the wire contract's `Read` failure. */
function failedReadCall(input: Record<string, unknown>, error: string, cwd: string): PostToolCall | undefined {
	if (typeof input.path !== "string") return undefined;
	const file = input.path.trim().replace(READ_SELECTORS, "");
	if (file.length === 0 || URL_PATH.test(file)) return undefined;
	return {
		hook_event_name: "PostToolUseFailure",
		tool_name: "Read",
		tool_input: { file_path: file },
		cwd,
		error,
	};
}

/**
 * Map an OMP tool result onto a post-tool event. A successful edit becomes
 * `PostToolUse`. A failed read becomes `PostToolUseFailure` with the error
 * text, which Rust checks for a missing path. Other results are not sent.
 */
export function postToolCall(result: OmpToolResult, cwd: string): PostToolCall | undefined {
	if (!isObject(result.input)) return undefined;
	if (result.isError === true) {
		return result.toolName === "read" ? failedReadCall(result.input, resultText(result.content), cwd) : undefined;
	}
	return editCall(result.toolName, result.input, cwd);
}
