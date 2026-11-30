import { Switch as SdkSwitch, SwitchThumb } from '@ui-sdk/react/switch';
import * as React from 'react';

import { cn } from '@/lib/utils';

function Switch({
    className,
    size = 'default',
    ...props
}: Omit<React.ComponentProps<typeof SdkSwitch>, 'className'> & {
    className?: string;
    size?: 'sm' | 'default';
}) {
    return (
        <SdkSwitch
            data-slot="switch"
            data-size={size}
            className={cn(
                'peer group/switch inline-flex shrink-0 items-center rounded-full border border-transparent shadow-xs transition-all outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 data-[size=default]:h-[1.15rem] data-[size=default]:w-8 data-[size=sm]:h-3.5 data-[size=sm]:w-6 data-checked:bg-primary data-unchecked:bg-input dark:data-unchecked:bg-input/80',
                className,
            )}
            {...props}
        >
            <SwitchThumb
                data-slot="switch-thumb"
                className="pointer-events-none block rounded-full bg-background ring-0 transition-transform group-data-[size=default]/switch:size-4 group-data-[size=sm]/switch:size-3 data-checked:translate-x-[calc(100%-2px)] data-unchecked:translate-x-0 dark:data-checked:bg-primary-foreground dark:data-unchecked:bg-foreground"
            />
        </SdkSwitch>
    );
}

export { Switch };
