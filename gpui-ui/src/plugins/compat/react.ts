// Stand-in for Zotero's bundled `react`: just enough for plugin code that builds descriptors (zotero-plugin-toolkit's VirtualizedTableHelper,
// hand-written createElement calls). There is no reconciler: react-dom.ts mounts descriptors once and components repaint themselves.

export const REACT_ELEMENT = Symbol.for("react.element");
export const Fragment: unique symbol = Symbol.for("react.fragment") as never;

export interface ReactElement {
	$$typeof: symbol;
	type: unknown;
	key: string | number | null;
	ref: unknown;
	props: Record<string, unknown> & { children?: unknown };
}

export function createElement(type: unknown, config?: Record<string, unknown> | null, ...children: unknown[]): ReactElement {
	const props: Record<string, unknown> = {};
	let key: string | number | null = null;
	let ref: unknown = null;
	if (config) {
		for (const k of Object.keys(config)) {
			if (k === "key") key = config.key == null ? null : (config.key as string | number);
			else if (k === "ref") ref = config.ref;
			else if (k !== "__self" && k !== "__source") props[k] = config[k];
		}
	}
	if (children.length === 1) props.children = children[0];
	else if (children.length > 1) props.children = children;
	const defaults = (type as { defaultProps?: Record<string, unknown> } | null)?.defaultProps;
	if (defaults) for (const k of Object.keys(defaults)) if (props[k] === undefined) props[k] = defaults[k];
	return { $$typeof: REACT_ELEMENT, type, key, ref, props };
}

export const isValidElement = (o: unknown): o is ReactElement =>
	typeof o === "object" && o !== null && (o as ReactElement).$$typeof === REACT_ELEMENT;

export function cloneElement(el: ReactElement, config?: Record<string, unknown> | null, ...children: unknown[]): ReactElement {
	const next = createElement(el.type, { ...el.props, key: el.key, ref: el.ref, ...config }, ...children);
	if (!children.length && config?.children === undefined) next.props.children = el.props.children;
	return next;
}

/** React.Component: `setState` merges and asks the mounted instance to repaint (set by react-dom). */
export class Component<P = Record<string, unknown>, S = Record<string, unknown>> {
	static isReactComponent = true;
	props: P;
	state: S = {} as S;
	/** @internal react-dom: repaint this instance's subtree */
	_repaint?: () => void;
	constructor(props: P) {
		this.props = props;
	}
	setState(partial: Partial<S> | ((s: S, p: P) => Partial<S> | null), cb?: () => void): void {
		const next = typeof partial === "function" ? partial(this.state, this.props) : partial;
		if (next) this.state = { ...this.state, ...next };
		this.forceUpdate(cb);
	}
	forceUpdate(cb?: () => void): void {
		this._repaint?.();
		cb?.();
	}
	render(): unknown {
		return null;
	}
}
export class PureComponent<P = Record<string, unknown>, S = Record<string, unknown>> extends Component<P, S> {}

export function createRef<T = unknown>(): { current: T | null } {
	return { current: null };
}
export const memo = <T>(c: T): T => c;
export const Children = {
	toArray: (c: unknown): unknown[] => (c == null ? [] : Array.isArray(c) ? c.flat(Infinity) : [c]),
	map: (c: unknown, fn: (x: unknown, i: number) => unknown): unknown[] => Children.toArray(c).map(fn),
	forEach: (c: unknown, fn: (x: unknown, i: number) => void): void => void Children.toArray(c).forEach(fn),
	count: (c: unknown): number => Children.toArray(c).length,
	only: (c: unknown): unknown => c,
};

const React = {
	createElement,
	Fragment,
	isValidElement,
	cloneElement,
	Component,
	PureComponent,
	createRef,
	memo,
	Children,
	version: "18.0.0",
};
export default React;
