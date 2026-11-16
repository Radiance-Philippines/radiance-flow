import type { ComponentProps } from 'react';
import { Link as RouterLink } from 'react-router';

/** A link inside the app (the ported pages say `href`) */
export function Link({
    href,
    ...props
}: Omit<ComponentProps<typeof RouterLink>, 'to'> & { href: string }) {
    return <RouterLink to={href} {...props} />;
}
