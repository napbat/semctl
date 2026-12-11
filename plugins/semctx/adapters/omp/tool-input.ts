// OMP internal URLs (`omp://`, `local://`, `skill://`, `artifact://`, ...) and
// web URLs name harness or remote resources, not repository files. OMP also
// accepts the single-slash alias (`omp:/tools`). The scheme has two or more
// characters, so a Windows drive path (`C:/repo`) never matches.
export const URL_PATH = /^[a-z][a-z0-9+.-]+:\//i;
// OMP accepts a trailing line selector on one file (`src/lib.rs:10-20`).
export const LINE_SELECTOR = /:(?=[^:]*\d)[\d,+-]+$/;

export const isObject = (input: unknown): input is Record<string, unknown> =>
	input !== null && typeof input === "object" && !Array.isArray(input);

/** A tool call in the Claude-shaped wire contract that `semctl hook` reads. */
export interface HookToolCall {
	tool_name: string;
	tool_input: Record<string, unknown>;
	cwd: string;
}
