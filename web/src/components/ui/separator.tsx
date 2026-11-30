import { Separator as SdkSeparator } from '@ui-sdk/react/separator';
import * as React from 'react';

import { cn } from '@/lib/utils';

function Separator({
    className,
    orientation = 'horizontal',
    ...props
}: Omit<React.ComponentProps<typeof SdkSeparator>, 'className'> & { className?: string }) {
    return (
        <SdkSeparator
            data-slot="separator-root"
            orientation={orientation}
            className={cn(
                'shrink-0 bg-border data-[orientation=horizontal]:h-px data-[orientation=horizontal]:w-full data-[orientation=vertical]:h-full data-[orientation=vertical]:w-px',
                className,
            )}
            {...props}
        />
    );
}

export { Separator };
