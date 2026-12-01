import type { JSXNode, UiNode } from "@oh-my-pi/pi-tui";
import type { TspKind, TspProps } from "@oh-my-pi/pi-wire";
import type { DescribeContext, NativeChild, NativeKey, NativeNode, NativeUiEvent, NativeView } from "./native-node";
import type { NativeStylesheet } from "./native-styles";

/** One reactive value of the host runtime. Reading it inside a node region subscribes that region. */
export interface UiSignal<T> {
	(): T;
	set(value: T): void;
	peek(): T;
}

/**
 * The OMP pi-tui primitives the bridge uses. The extension entry point supplies the host's bundled instances,
 * so the adapter modules stay importable without OMP.
 */
export interface UiRuntime {
	/** A retained pi-tui node: `new UiNode(kind, attributes, key)`. */
	node(kind: string, attributes: Readonly<Record<string, unknown>>, key?: string): UiNode;
	signal<T>(value: T): UiSignal<T>;
	/** Run `fn` in a detached reactive owner that lives until `dispose` is called. */
	createRoot<T>(fn: (dispose: () => void) => T): T;
	/** Read inside `fn` without subscribing the running computation. */
	untrack<T>(fn: () => T): T;
	/** Whether a Tern terminal draws the surface now (reactive). */
	native(): boolean;
	/** Whether the native terminal draws `kind` (reactive). */
	supports(kind: string): boolean;
	/** Whether the active theme is dark (reactive). */
	dark(): boolean;
	/** `text` cut to `width` cells. */
	truncate(text: string, width: number): string;
	/** `text` wrapped at word boundaries to rows of at most `width` cells. */
	wrap(text: string, width: number): string[];
	/** Send one stylesheet to the native terminal, outside the frame stream. */
	writeStylesheet(sheet: NativeStylesheet): void;
}

export type NativeOverlayProps = TspProps<"overlay">;

/** One host mount point: a widget, a tool card, or a `ctx.ui.custom` view. */
export interface NativeSurface {
	/** Draw every view of this surface again. */
	requestRender(): void;
	/**
	 * Output for a widget factory or a tool render hook. The host evaluates it inside its own mount point:
	 * the view's description in Tern, its rows in a plain terminal.
	 */
	render(view: NativeView): JSXNode;
	/**
	 * The root node of a `ctx.ui.custom` overlay. Tern draws an `overlay` sheet with `props`; a plain terminal
	 * draws the view's rows. The root takes keyboard focus and passes keys to `view.handleKey`.
	 */
	overlay(view: NativeView, props: NativeOverlayProps): UiNode;
	/** Release the overlay roots of this surface. Call it once the overlay closes. */
	dispose(): void;
}

export interface NativeHost {
	surface(): NativeSurface;
	/** Whether a Tern terminal draws the surface now. The read never subscribes the caller. */
	native(): boolean;
	/** Plain-terminal word wrap. */
	wrap(text: string, width: number): string[];
}

// JSX reserves these attribute names for node identity, the node callback and the reveal operation.
const WIRE_PROPS: Readonly<Record<string, string>> = { key: "propKey", ref: "propRef", reveal: "propReveal" };

const isNode = (child: NativeChild): child is NativeNode => "k" in child;

/**
 * The bridge from adapter views to OMP's reactive pi-tui. Each surface owns a revision signal. A region reads
 * that revision, rebuilds the description, and lets the native reconciler send only the changed props.
 * Settled transcript blocks are described again whole, so only the surface whose view changed is repainted.
 */
export function createNativeHost(runtime: UiRuntime, styles: readonly NativeStylesheet[]): NativeHost {
	// Tern drops stylesheets with its surface. A plain-terminal frame between two native frames marks a new session.
	let stylesSent = false;

	function surface(): NativeSurface {
		const revision = runtime.signal(0);
		const roots: (() => void)[] = [];
		const requestRender = () => revision.set(revision.peek() + 1);
		const rows = (view: NativeView, onKey?: (input: NativeKey) => boolean) => runtime.node("canvas", {
			paint: (width: number) => {
				revision();
				return view.render(width).map(row => runtime.truncate(row, width));
			},
			...(onKey ? { onKey } : {}),
		});
		const build = (child: NativeChild, owner: NativeView, path: string, cx: DescribeContext): UiNode => {
			if (!isNode(child)) {
				const described = child.describe?.(cx);
				// A nested view is its own event boundary: its key paths start at its root node.
				return described ? build(described, child, "", cx) : rows(child);
			}
			const attributes: Record<string, unknown> = {
				onEvent: (event: NativeUiEvent) => {
					owner.handleNativeEvent?.({ ...event, key: path });
					requestRender();
				},
			};
			for (const [name, value] of Object.entries(child.p ?? {})) attributes[WIRE_PROPS[name] ?? name] = value;
			if (child.reveal !== undefined) attributes.reveal = child.reveal;
			if (child.scroll !== undefined) attributes.scroll = child.scroll;
			if (child.c?.length) {
				attributes.children = child.c.map((grandchild, index) => {
					const segment = (isNode(grandchild) ? grandchild.key : undefined) ?? String(index);
					return build(grandchild, owner, path ? `${path}/${segment}` : segment, cx);
				});
			}
			return runtime.node(child.k, attributes, child.key);
		};
		const region = (view: NativeView) => () => {
			if (!runtime.native()) {
				stylesSent = false;
				return rows(view);
			}
			revision();
			// `el` and the stylesheet verb are Tern extensions. Their nodes and rules arrive together.
			if (!stylesSent && runtime.supports("el")) {
				stylesSent = true;
				for (const sheet of styles) runtime.writeStylesheet(sheet);
			}
			const cx: DescribeContext = {
				// The host runtime does not expose the terminal's reduce-motion request. Tern applies its media query.
				reduceMotion: false,
				dark: runtime.dark(),
				supports: (kind: TspKind) => runtime.supports(kind),
				feature: name => name === "styles" && runtime.supports("el"),
			};
			const described = view.describe?.(cx);
			return described ? build(described, view, "", cx) : rows(view);
		};
		return {
			requestRender,
			render: region,
			overlay(view, props) {
				return runtime.createRoot(dispose => {
					roots.push(dispose);
					const onKey = (input: NativeKey) => {
						if (input.kind === "release" || !view.handleKey?.(input)) return false;
						requestRender();
						return true;
					};
					return runtime.native()
						? runtime.node("overlay", { ...props, onKey, children: region(view) })
						: rows(view, onKey);
				});
			},
			dispose() {
				for (const dispose of roots.splice(0)) dispose();
			},
		};
	}

	return {
		surface,
		native: () => runtime.untrack(runtime.native),
		wrap: (text, width) => runtime.wrap(text, width),
	};
}
