import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import { createInspectorRenderer, supportsInspector } from "./inspector";
import type { NativeHost } from "./native-host";

const HOOK = "renderResult";

/** The MCP tool members that select a renderer. */
interface McpTool {
	readonly mcpServerName?: unknown;
	readonly mcpToolName?: unknown;
}
interface Installation {
	owners: Set<ExtensionAPI>;
	original: PropertyDescriptor | undefined;
	installed: PropertyDescriptor;
}
const installations = new WeakMap<object, Installation>();

/**
 * Draw semctl result cards in Tern. Execution, approval, schemas and the card head stay with OMP.
 *
 * OMP mounts each MCP tool behind wrappers that forward only the members the tool has at mount time. The hook is
 * therefore an accessor on the shared MCP tool prototype, installed before the session mounts its tools. The
 * accessor returns a renderer only for raw semctx identities while Tern draws the session, so plain terminals keep
 * OMP's stock MCP card. OMP reads the hook when it creates a card.
 */
export function installMcpPresentation(pi: ExtensionAPI, prototype: object, host: Pick<NativeHost, "native" | "surface">): void {
	let installation = installations.get(prototype);
	if (installation?.owners.has(pi)) return;
	if (!installation) {
		const original = Object.getOwnPropertyDescriptor(prototype, HOOK);
		const renderers = new WeakMap<object, unknown>();
		const installed: PropertyDescriptor = {
			configurable: true,
			get(this: McpTool) {
				const server = this.mcpServerName, operation = this.mcpToolName;
				if (!host.native() || typeof server !== "string" || typeof operation !== "string" || !supportsInspector(server, operation)) {
					return original?.get ? original.get.call(this) : original?.value;
				}
				let renderer = renderers.get(this);
				if (!renderer) {
					// The renderer keeps the per-card state of this tool's retained results.
					renderer = createInspectorRenderer(server, operation)(host).renderResult;
					renderers.set(this, renderer);
				}
				return renderer;
			},
		};
		Object.defineProperty(prototype, HOOK, installed);
		installation = { owners: new Set(), original, installed };
		installations.set(prototype, installation);
	}
	installation.owners.add(pi);
	const shared = installation;
	pi.on("session_shutdown", () => {
		if (!shared.owners.delete(pi) || shared.owners.size > 0) return;
		installations.delete(prototype);
		// Another extension may have replaced the hook after us. It owns that change.
		if (Object.getOwnPropertyDescriptor(prototype, HOOK)?.get !== shared.installed.get) return;
		if (shared.original) Object.defineProperty(prototype, HOOK, shared.original);
		else Reflect.deleteProperty(prototype, HOOK);
	});
}
