import { mergeProps, renderElement } from '@ui-sdk/react/primitive';
import * as React from 'react';

/**
 * `asChild` for the sidebar kit's parts, built on UI SDK's `render`: the single child element
 * receives the part's props (classes, handlers and refs merge) and keeps its own children.
 */
function Slot({
    children,
    ...props
}: React.HTMLAttributes<HTMLElement> & {
    children?: React.ReactNode;
    ref?: React.Ref<HTMLElement>;
}) {
    if (!React.isValidElement<{ children?: React.ReactNode }>(children)) {
        return null;
    }

    return renderElement(
        'span',
        mergeProps(props, { children: children.props.children }),
        children,
    );
}

export { Slot };
