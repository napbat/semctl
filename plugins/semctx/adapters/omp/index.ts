import * as path from "node:path";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import { getAgentDir, VERSION } from "@oh-my-pi/pi-coding-agent";
import { MCPTool } from "@oh-my-pi/pi-coding-agent/mcp";
import { createRoot, nativeRendering, nativeSupports, signal, UiNode, type UiKind, untrack } from "@oh-my-pi/pi-tui";
import { writeTerminalSequence } from "@oh-my-pi/pi-tui/driver/session";
import { encodeTspJson } from "@oh-my-pi/pi-tui/native/apc";
import { truncate, wrap } from "@oh-my-pi/pi-tui/text/width";
import { currentTheme } from "@oh-my-pi/pi-tui/theme/runtime";
import { createSemctxExtension } from "./extension";
import { installMcpPresentation } from "./mcp-presentation";
import { createNativeHost } from "./native-host";
import { NATIVE_STYLES } from "./native-styles";
import { GraphAppearanceStore } from "./graph-appearance";

// Subagents bind the same extension factory. One host per process sends the stylesheets once per native session.
const host = createNativeHost({
	node: (kind, attributes, key) => new UiNode(kind as UiKind, attributes, key),
	signal,
	createRoot,
	untrack,
	native: nativeRendering,
	supports: nativeSupports,
	dark: () => currentTheme().dark,
	truncate: (text, width) => truncate(text, width, ""),
	wrap,
	// Tern advertises the styles verb. Stock OMP's encoder supports its framing, but its verb union does not include "s".
	writeStylesheet: sheet => writeTerminalSequence(encodeTspJson("s" as Parameters<typeof encodeTspJson>[0], sheet)),
}, NATIVE_STYLES);

export default function semctxExtension(pi: ExtensionAPI): void {
	// OMP copies the members of an MCP tool when it mounts the tool. Install before the session mounts its MCP tools.
	installMcpPresentation(pi, MCPTool.prototype, host);
	createSemctxExtension(
		host,
		undefined,
		new GraphAppearanceStore(path.join(getAgentDir(), "semctl", "graph-appearance.json")),
		VERSION,
	)(pi);
}
