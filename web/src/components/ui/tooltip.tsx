import {
    Tooltip,
    TooltipContent as SdkTooltipContent,
    TooltipTrigger as SdkTooltipTrigger,
} from '@ui-sdk/react/tooltip';
import * as React from 'react';

import { asChildProps } from '@/components/ui/as-child';
import { cn } from '@/lib/utils';

function TooltipTrigger({
    asChild,
    children,
    ...props
}: React.ComponentProps<typeof SdkTooltipTrigger> & { asChild?: boolean }) {
    return <SdkTooltipTrigger data-slot="tooltip-trigger" {...props} {...asChildProps(asChild, children)} />;
}

function TooltipContent({
    className,
    sideOffset = 4,
    ...props
}: Omit<React.ComponentProps<typeof SdkTooltipContent>, 'className'> & { className?: string }) {
    return (
        <SdkTooltipContent
            data-slot="tooltip-content"
            sideOffset={sideOffset}
            className={cn(
                'z-50 max-w-sm origin-(--transform-origin) rounded-md bg-primary px-3 py-1.5 text-xs text-primary-foreground transition-[opacity,scale] duration-100 data-ending-style:scale-95 data-ending-style:opacity-0 data-starting-style:scale-95 data-starting-style:opacity-0 motion-reduce:transition-none',
                className,
            )}
            {...props}
        />
    );
}

export { Tooltip, TooltipTrigger, TooltipContent };
