import {
    Select as SdkSelect,
    SelectContent as SdkSelectContent,
    SelectGroup as SdkSelectGroup,
    SelectGroupLabel,
    SelectItem as SdkSelectItem,
    SelectItemIndicator,
    SelectItemText,
    SelectSeparator as SdkSelectSeparator,
    SelectTrigger as SdkSelectTrigger,
    SelectValue as SdkSelectValue,
    type SelectProps as SdkSelectProps,
} from '@ui-sdk/react/select';
import { CheckIcon, ChevronDownIcon } from 'lucide-react';
import * as React from 'react';

import { cn } from '@/lib/utils';

type WithClass<T> = Omit<T, 'className'> & { className?: string };

type SelectProps = Omit<
    SdkSelectProps<string, false>,
    'value' | 'defaultValue' | 'onValueChange' | 'multiple'
> & {
    value?: string;
    defaultValue?: string;
    onValueChange?: (value: string) => void;
};

/** Single-choice select with string values; an empty string shows the placeholder. */
function Select({ value, defaultValue, onValueChange, ...props }: SelectProps) {
    return (
        <SdkSelect
            value={value === undefined ? undefined : value || null}
            defaultValue={defaultValue || undefined}
            onValueChange={(next) => {
                if (next !== null) onValueChange?.(next);
            }}
            {...props}
        />
    );
}

function SelectGroup({ ...props }: React.ComponentProps<typeof SdkSelectGroup>) {
    return <SdkSelectGroup data-slot="select-group" {...props} />;
}

function SelectValue({ className, ...props }: WithClass<React.ComponentProps<typeof SdkSelectValue>>) {
    return (
        <SdkSelectValue
            data-slot="select-value"
            className={cn('line-clamp-1 flex items-center gap-2', className)}
            {...props}
        />
    );
}

function SelectTrigger({
    className,
    size = 'default',
    children,
    ...props
}: WithClass<Omit<React.ComponentProps<typeof SdkSelectTrigger>, 'children'>> & {
    size?: 'sm' | 'default';
    children?: React.ReactNode;
}) {
    return (
        <SdkSelectTrigger
            data-slot="select-trigger"
            data-size={size}
            className={cn(
                "border-input data-placeholder:text-muted-foreground [&_svg:not([class*='text-'])]:text-muted-foreground focus-visible:border-ring focus-visible:ring-ring/50 aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40 aria-invalid:border-destructive dark:bg-input/30 dark:hover:bg-input/50 flex w-fit items-center justify-between gap-2 rounded-md border bg-transparent px-3 py-2 text-sm whitespace-nowrap shadow-xs transition-[color,box-shadow] outline-none focus-visible:ring-[3px] disabled:cursor-not-allowed disabled:opacity-50 data-[size=default]:h-9 data-[size=sm]:h-8 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
                className,
            )}
            {...props}
        >
            {children}
            <ChevronDownIcon aria-hidden="true" className="size-4 opacity-50" />
        </SdkSelectTrigger>
    );
}

function SelectContent({
    className,
    sideOffset = 8,
    ...props
}: WithClass<React.ComponentProps<typeof SdkSelectContent>>) {
    return (
        <SdkSelectContent
            data-slot="select-content"
            side="bottom"
            align="center"
            sideOffset={sideOffset}
            alignItemWithTrigger={false}
            className={cn(
                'bg-popover text-popover-foreground z-50 max-h-(--available-height) min-w-[max(8rem,var(--anchor-width))] origin-(--transform-origin) overflow-x-hidden overflow-y-auto rounded-md border p-1 shadow-md transition-[opacity,scale] duration-150 data-ending-style:scale-95 data-ending-style:opacity-0 data-starting-style:scale-95 data-starting-style:opacity-0 motion-reduce:transition-none',
                className,
            )}
            {...props}
        />
    );
}

function SelectLabel({ className, ...props }: WithClass<React.ComponentProps<typeof SelectGroupLabel>>) {
    return (
        <SelectGroupLabel
            data-slot="select-label"
            className={cn('text-muted-foreground px-2 py-1.5 text-xs', className)}
            {...props}
        />
    );
}

function SelectItem({
    className,
    children,
    ...props
}: WithClass<Omit<React.ComponentProps<typeof SdkSelectItem>, 'children'>> & {
    children?: React.ReactNode;
}) {
    return (
        <SdkSelectItem
            data-slot="select-item"
            className={cn(
                "data-highlighted:bg-accent data-highlighted:text-accent-foreground [&_svg:not([class*='text-'])]:text-muted-foreground relative flex w-full cursor-default items-center gap-2 rounded-sm py-1.5 pr-8 pl-2 text-sm outline-hidden select-none data-disabled:pointer-events-none data-disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
                className,
            )}
            {...props}
        >
            {typeof children === 'string' ? <SelectItemText>{children}</SelectItemText> : children}
            <SelectItemIndicator
                data-slot="select-item-indicator"
                className="absolute right-2 flex size-3.5 items-center justify-center before:content-none"
            >
                <CheckIcon aria-hidden="true" className="size-4" />
            </SelectItemIndicator>
        </SdkSelectItem>
    );
}

function SelectSeparator({ className, ...props }: WithClass<React.ComponentProps<typeof SdkSelectSeparator>>) {
    return (
        <SdkSelectSeparator
            data-slot="select-separator"
            className={cn('bg-border pointer-events-none -mx-1 my-1 h-px', className)}
            {...props}
        />
    );
}

export {
    Select,
    SelectContent,
    SelectGroup,
    SelectItem,
    SelectLabel,
    SelectSeparator,
    SelectTrigger,
    SelectValue,
};
