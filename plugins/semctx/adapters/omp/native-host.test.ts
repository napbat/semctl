import { describe, expect, test } from "bun:test";
import { createNativeHost, type UiRuntime, type UiSignal } from "./native-host";
import type { NativeKey, NativeNode, NativeUiEvent, NativeView } from "./native-node";
import type { NativeStylesheet } from "./native-styles";

interface FakeNode {
	kind: string;
	attributes: Record<string, unknown>;
	key?: string;
}
type Handlers = { onEvent?: (event: NativeUiEvent) => void; onKey?: (key: NativeKey) => boolean; paint?: (width: number) => readonly string[] };

function runtime(options: { native?: boolean; supports?: (kind: string) => boolean } = {}) {
	const state = { native: options.native ?? true, sheets: [] as string[], revisions: [] as UiSignal<number>[], disposed: 0 };
	const fake: UiRuntime = {
		node: (kind, attributes, key) => ({ kind, attributes: { ...attributes }, key }) satisfies FakeNode as never,
		signal<T>(value: T) {
			let current = value;
			const read = (() => current) as UiSignal<T>;
			read.set = next => { current = next; };
			read.peek = () => current;
			if (typeof value === "number") state.revisions.push(read as unknown as UiSignal<number>);
			return read;
		},
		createRoot: fn => fn(() => { state.disposed++; }),
		untrack: fn => fn(),
		native: () => state.native,
		supports: kind => state.native && (options.supports?.(kind) ?? true),
		dark: () => true,
		truncate: (text, width) => text.slice(0, width),
		wrap: (text, width) => [text.slice(0, width)],
		writeStylesheet: sheet => { state.sheets.push(sheet.name); },
	};
	return { fake, state };
}
const styles: NativeStylesheet[] = [{ name: "first", css: "" }, { name: "second", css: "" }];
const key = (id: string, kind: NativeKey["kind"] = "press"): NativeKey => ({ id, kind, raw: id });
const handlers = (node: unknown) => (node as FakeNode).attributes as Handlers;
const children = (node: unknown) => ((node as FakeNode).attributes.children ?? []) as FakeNode[];

describe("native host bridge", () => {
	test("descriptions become pi-tui nodes with JSX-reserved wire props renamed and node fields kept", () => {
		const { fake } = runtime();
		const view: NativeView = {
			render: () => [],
			describe: (): NativeNode => ({ k: "col", key: "root", p: { gap: "sm", key: "wire-key" } as never, c: [
				{ k: "text", key: "title", reveal: { at: "nearest", n: 2 }, p: { text: "Title" } },
				{ k: "col", scroll: { by: "page-down", n: 1 }, p: { role: "body" } },
			] }),
		};
		const node = (createNativeHost(fake, []).surface().render(view) as unknown as () => FakeNode)();
		expect(node).toMatchObject({ kind: "col", key: "root", attributes: { gap: "sm", propKey: "wire-key" } });
		expect(node.attributes.key).toBeUndefined();
		expect(children(node)).toMatchObject([
			{ kind: "text", key: "title", attributes: { text: "Title", reveal: { at: "nearest", n: 2 } } },
			{ kind: "col", attributes: { role: "body", scroll: { by: "page-down", n: 1 } } },
		]);
	});

	test("events reach the view that described the node with its key path below that view's root, then repaint", () => {
		const { fake, state } = runtime();
		const outer: NativeUiEvent[] = [], inner: NativeUiEvent[] = [];
		const nested: NativeView = {
			render: () => [],
			describe: () => ({ k: "row", key: "nested-root", c: [{ k: "text", key: "chip", p: { text: "chip" } }] }),
			handleNativeEvent: event => inner.push(event),
		};
		const view: NativeView = {
			render: () => [],
			describe: () => ({ k: "col", c: [{ k: "col", key: "body", c: [{ k: "text", p: { text: "first" } }, nested] }] }),
			handleNativeEvent: event => outer.push(event),
		};
		const surface = createNativeHost(fake, []).surface();
		const root = (surface.render(view) as unknown as () => FakeNode)();
		const body = children(root)[0], [first, nestedRoot] = children(body);
		const revision = state.revisions.at(-1)!;
		handlers(first).onEvent!({ type: "action", key: "wire/id/that/omp/computed", act: "open", mods: [] });
		handlers(root).onEvent!({ type: "toggle", key: "ignored", collapsed: true });
		handlers(nestedRoot).onEvent!({ type: "select", key: "ignored", item: "x" });
		handlers(children(nestedRoot)[0]).onEvent!({ type: "action", key: "ignored", act: "hit", mods: ["shift"] });
		expect(outer).toEqual([
			{ type: "action", key: "body/0", act: "open", mods: [] },
			{ type: "toggle", key: "", collapsed: true },
		]);
		expect(inner).toEqual([
			{ type: "select", key: "", item: "x" },
			{ type: "action", key: "chip", act: "hit", mods: ["shift"] },
		]);
		expect(revision.peek()).toBe(4);
	});

	test("plain terminals and views without a description draw the view's rows cut to the width", () => {
		const view: NativeView = { render: width => ["a long first row", `width ${width}`], describe: () => null };
		for (const native of [false, true]) {
			const { fake } = runtime({ native });
			const node = (createNativeHost(fake, []).surface().render(view) as unknown as () => FakeNode)();
			expect(node.kind).toBe("canvas");
			expect(handlers(node).paint!(7)).toEqual(["a long ", "width 7"]);
		}
	});

	test("stylesheets go out once per native session and again after a plain-terminal frame", () => {
		const { fake, state } = runtime();
		const view: NativeView = { render: () => [], describe: () => ({ k: "col" }) };
		const host = createNativeHost(fake, styles), region = host.surface().render(view) as unknown as () => unknown;
		region();
		host.surface().render(view);
		region();
		expect(state.sheets).toEqual(["first", "second"]);
		state.native = false;
		region();
		state.native = true;
		region();
		expect(state.sheets).toEqual(["first", "second", "first", "second"]);
		const plain = runtime({ supports: kind => kind !== "el" });
		(createNativeHost(plain.fake, styles).surface().render(view) as unknown as () => unknown)();
		expect(plain.state.sheets).toEqual([]);
	});

	test("the styles feature follows the native el kind", () => {
		const features: boolean[] = [];
		const view: NativeView = { render: () => [], describe: cx => { features.push(cx.feature("styles"), cx.feature("aside")); return { k: "col" }; } };
		for (const supported of [true, false]) {
			const { fake } = runtime({ supports: kind => supported || kind !== "el" });
			(createNativeHost(fake, []).surface().render(view) as unknown as () => unknown)();
		}
		expect(features).toEqual([true, false, false, false]);
	});

	test("overlay keys reach the view; releases and ignored keys stay with the host", () => {
		for (const native of [true, false]) {
			const { fake, state } = runtime({ native });
			const seen: string[] = [];
			const view: NativeView = {
				render: () => ["rows"],
				describe: () => ({ k: "text", p: { text: "body" } }),
				handleKey: input => { seen.push(input.id); return input.id === "down"; },
			};
			const surface = createNativeHost(fake, []).surface();
			const root = surface.overlay(view, { role: "omp.overlay.test", size: "md", modal: true }) as unknown as FakeNode;
			const revision = state.revisions.at(-1)!;
			expect(root.kind).toBe(native ? "overlay" : "canvas");
			if (native) expect(root.attributes).toMatchObject({ role: "omp.overlay.test", size: "md", modal: true });
			const onKey = handlers(root).onKey!;
			expect(onKey(key("down", "release"))).toBe(false);
			expect(onKey(key("x"))).toBe(false);
			expect(revision.peek()).toBe(0);
			expect(onKey(key("down"))).toBe(true);
			expect(revision.peek()).toBe(1);
			expect(seen).toEqual(["x", "down"]);
			surface.dispose();
			surface.dispose();
			expect(state.disposed).toBe(1);
		}
	});
});
