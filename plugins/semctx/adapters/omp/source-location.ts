import type { Hit, SourcePosition } from "./inspector";

/** The start of a declaration's name, else the start of an occurrence. */
export function anchorPosition(h: Hit): SourcePosition | undefined { return (h.nameRange ?? h.range)?.start; }

/** semctl's location rule: `:line:column` (character column) of the name or the occurrence, else `:start-end` of a chunk. */
export function anchor(h: Hit): string {
	const at = anchorPosition(h);
	return at ? `:${at.line}:${at.column}` : h.chunk ? `:${h.chunk.lineStart}-${h.chunk.lineEnd}` : "";
}
