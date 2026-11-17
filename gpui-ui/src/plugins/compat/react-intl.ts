// Stand-in for `react-intl`: zotero-plugin-toolkit wraps its table in an IntlProvider, which here just renders its children.
export const IntlProvider = (props: { children?: unknown }): unknown => props.children ?? null;
export const FormattedMessage = (props: { id?: string; defaultMessage?: string }): unknown => props.defaultMessage ?? props.id ?? "";
export default { IntlProvider, FormattedMessage };
