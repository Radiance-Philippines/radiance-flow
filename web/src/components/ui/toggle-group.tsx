import { SegmentedControl, SegmentedControlItem } from '@ui-sdk/react/segmented-control';
import { type VariantProps } from 'class-variance-authority';
import * as React from 'react';

import { toggleVariants } from '@/components/ui/toggle';
import { cn } from '@/lib/utils';

const ToggleGroupContext = React.createContext<VariantProps<typeof toggleVariants>>({
    size: 'default',
    variant: 'default',
});

type GroupProps = Omit<
    React.ComponentProps<typeof SegmentedControl>,
    'className' | 'value' | 'defaultValue' | 'onValueChange' | 'children'
> &
    VariantProps<typeof toggleVariants> & {
        className?: string;
        children?: React.ReactNode;
        /** One choice at a time, as a radio group (a UI SDK segmented control). */
        type?: 'single';
        value?: string;
        defaultValue?: string;
        onValueChange?: (value: string) => void;
    };

function ToggleGroup({ className, variant, size, children, type: _type, onValueChange, ...props }: GroupProps) {
    return (
        <SegmentedControl
            data-slot="toggle-group"
            data-variant={variant}
            data-size={size}
            className={cn(
                'group/toggle-group flex items-center rounded-md data-[variant=outline]:shadow-xs',
                className,
            )}
            onValueChange={onValueChange && ((next) => onValueChange(next ?? ''))}
            {...props}
        >
            <ToggleGroupContext.Provider value={{ variant, size }}>{children}</ToggleGroupContext.Provider>
        </SegmentedControl>
    );
}

function ToggleGroupItem({
    className,
    children,
    variant,
    size,
    ...props
}: Omit<React.ComponentProps<typeof SegmentedControlItem>, 'className' | 'children'> & {
    className?: string;
    children?: React.ReactNode;
} & VariantProps<typeof toggleVariants>) {
    const context = React.useContext(ToggleGroupContext);

    return (
        <SegmentedControlItem
            data-slot="toggle-group-item"
            data-variant={context.variant || variant}
            data-size={context.size || size}
            className={cn(
                toggleVariants({
                    variant: context.variant || variant,
                    size: context.size || size,
                }),
                'data-checked:bg-accent data-checked:text-accent-foreground min-w-0 shrink-0 rounded-none shadow-none first-of-type:rounded-l-md last-of-type:rounded-r-md focus:z-10 focus-visible:z-10 data-[variant=outline]:border-l-0 data-[variant=outline]:first-of-type:border-l',
                className,
            )}
            {...props}
        >
            {children}
        </SegmentedControlItem>
    );
}

export { ToggleGroup, ToggleGroupItem };
