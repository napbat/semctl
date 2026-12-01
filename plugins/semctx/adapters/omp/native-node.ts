import type { KeyEvent, UiEvent } from "@oh-my-pi/pi-tui";
import type { TspKind, TspProps, TspScrollBy } from "@oh-my-pi/pi-wire";

/**
 * The adapter's native description model. A view describes one TSP (Tern Surface Protocol) tree without ids.
 * `native-host.ts` turns the description into pi-tui nodes. Plain terminals draw the view's `render` rows.
 */
export type NativeNode = {
	[K in TspKind]: {
		readonly k: K;
		readonly p?: TspProps<K>;
		readonly c?: readonly NativeChild[];
		/** Identity among siblings. Event keys use it as one path segment; the child index is the default. */
		readonly key?: string;
		/** Scroll the node into view when it is added, or whenever `n` changes. */
		readonly reveal?: NativeRevealAt | NativeReveal;
		/** Move the scroller that holds the node whenever `n` changes. */
		readonly scroll?: NativeScroll;
	};
}[TspKind];

export type NativeRevealAt = "start" | "end" | "nearest";

export interface NativeReveal {
	readonly at: NativeRevealAt;
	readonly n: number;
}

export interface NativeScroll {
	readonly by: TspScrollBy;
	readonly n: number;
}

/** A described node, or a nested view that describes itself and receives the events of its own nodes. */
export type NativeChild = NativeNode | NativeView;

/** A user action on a described node. `key` is the node's key path below the root node of the view that described it. */
export type NativeUiEvent = UiEvent;

/** One decoded key. Compare `id` (`up`, `ctrl+c`) or the printable `text`. */
export type NativeKey = KeyEvent;

/** What a view may consult while it describes itself. */
export interface DescribeContext {
	/** Graph and status motion is reduced. */
	readonly reduceMotion: boolean;
	/** The active theme is dark. */
	readonly dark: boolean;
	/** Whether the native terminal draws `kind`. Always false in a plain terminal. */
	supports(kind: TspKind): boolean;
	/** Whether the native terminal advertises protocol feature `name`. */
	feature(name: string): boolean;
}

/** One adapter view. The host repaints it after each event or key that it receives. */
export interface NativeView {
	/** Rows for a plain terminal. No row may be wider than `width`. */
	render(width: number): readonly string[];
	/** The native description; `null` draws the `render` rows instead. */
	describe?(cx: DescribeContext): NativeNode | null;
	handleNativeEvent?(event: NativeUiEvent): void;
	/** A key while the view has keyboard focus. Return true when the view acted on it; other keys reach the host. */
	handleKey?(key: NativeKey): boolean;
	dispose?(): void;
}
