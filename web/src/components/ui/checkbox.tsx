import { Checkbox as SdkCheckbox, CheckboxIndicator } from '@ui-sdk/react/checkbox';
import { CheckIcon } from 'lucide-react';
import * as React from 'react';

import { cn } from '@/lib/utils';

function Checkbox({
    className,
    ...props
}: Omit<React.ComponentProps<typeof SdkCheckbox>, 'className'> & { className?: string }) {
    return (
        <SdkCheckbox
            data-slot="checkbox"
            className={cn(
                'peer flex size-4 shrink-0 items-center justify-center rounded-[4px] border border-input shadow-xs transition-shadow outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40 data-checked:border-primary data-checked:bg-primary data-checked:text-primary-foreground',
                className,
            )}
            {...props}
        >
            <CheckboxIndicator
                data-slot="checkbox-indicator"
                className="flex items-center justify-center text-current transition-none before:content-none after:content-none"
            >
                <CheckIcon aria-hidden="true" className="size-3.5" />
            </CheckboxIndicator>
        </SdkCheckbox>
    );
}

export { Checkbox };
