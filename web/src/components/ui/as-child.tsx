import * as React from 'react';

/**
 * Keeps the `asChild` call sites working on top of UI SDK's `render`: the single child element
 * becomes the part's element and its own children become the part's children.
 */
function asChildProps<C>(
    asChild: boolean | undefined,
    children: C,
): { render?: React.ReactElement; children: C | React.ReactNode } {
    if (!asChild || !React.isValidElement<{ children?: React.ReactNode }>(children)) {
        return { children };
    }

    return {
        render: React.cloneElement(children, { children: undefined }),
        children: children.props.children,
    };
}

export { asChildProps };
