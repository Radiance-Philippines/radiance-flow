import {
    Popover,
    PopoverContent as SdkPopoverContent,
    PopoverTrigger as SdkPopoverTrigger,
} from '@ui-sdk/react/popover';
import * as React from 'react';

import { asChildProps } from '@/components/ui/as-child';
import { cn } from '@/lib/utils';

function PopoverTrigger({
    asChild,
    children,
    ...props
}: React.ComponentProps<typeof SdkPopoverTrigger> & { asChild?: boolean }) {
    return <SdkPopoverTrigger data-slot="popover-trigger" {...props} {...asChildProps(asChild, children)} />;
}

function PopoverContent({
    className,
    align = 'start',
    sideOffset = 4,
    ...props
}: Omit<React.ComponentProps<typeof SdkPopoverContent>, 'className'> & { className?: string }) {
    return (
        <SdkPopoverContent
            data-slot="popover-content"
            align={align}
            sideOffset={sideOffset}
            className={cn(
                'z-50 w-72 origin-(--transform-origin) rounded-md border bg-popover p-4 text-popover-foreground shadow-md outline-hidden transition-[opacity,scale] duration-150 data-ending-style:scale-95 data-ending-style:opacity-0 data-starting-style:scale-95 data-starting-style:opacity-0 motion-reduce:transition-none',
                className,
            )}
            {...props}
        />
    );
}

export { Popover, PopoverContent, PopoverTrigger };
