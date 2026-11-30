import {
    Menu,
    MenuCheckboxItem,
    MenuContent,
    MenuGroup,
    MenuGroupLabel,
    MenuItem,
    MenuItemIndicator,
    MenuRadioGroup,
    MenuRadioItem,
    MenuSeparator,
    MenuShortcut,
    MenuSub,
    MenuSubContent,
    MenuSubTrigger,
    MenuTrigger,
} from '@ui-sdk/react/menu';
import { CheckIcon, ChevronRightIcon, CircleIcon } from 'lucide-react';
import * as React from 'react';

import { asChildProps } from '@/components/ui/as-child';
import { cn } from '@/lib/utils';

type WithClass<T> = Omit<T, 'className'> & { className?: string };

const DropdownMenu = Menu;
const DropdownMenuGroup = MenuGroup;
const DropdownMenuRadioGroup = MenuRadioGroup;
const DropdownMenuSub = MenuSub;

function DropdownMenuTrigger({
    asChild,
    children,
    ...props
}: React.ComponentProps<typeof MenuTrigger> & { asChild?: boolean }) {
    return <MenuTrigger data-slot="dropdown-menu-trigger" {...props} {...asChildProps(asChild, children)} />;
}

const contentClass =
    'bg-popover text-popover-foreground z-50 max-h-(--available-height) min-w-[8rem] origin-(--transform-origin) overflow-x-hidden overflow-y-auto rounded-md border p-1 shadow-md transition-[opacity,scale] duration-150 data-ending-style:scale-95 data-ending-style:opacity-0 data-starting-style:scale-95 data-starting-style:opacity-0 motion-reduce:transition-none';

function DropdownMenuContent({
    className,
    sideOffset = 4,
    ...props
}: WithClass<React.ComponentProps<typeof MenuContent>>) {
    return (
        <MenuContent
            data-slot="dropdown-menu-content"
            sideOffset={sideOffset}
            className={cn(contentClass, className)}
            {...props}
        />
    );
}

const itemBase =
    "data-highlighted:bg-accent data-highlighted:text-accent-foreground [&_svg:not([class*='text-'])]:text-muted-foreground relative flex cursor-default items-center gap-2 rounded-sm px-2 py-1.5 text-sm outline-hidden select-none data-disabled:pointer-events-none data-disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4";

function DropdownMenuItem({
    className,
    inset,
    variant = 'default',
    ...props
}: WithClass<React.ComponentProps<typeof MenuItem>> & {
    inset?: boolean;
    variant?: 'default' | 'destructive';
}) {
    return (
        <MenuItem
            data-slot="dropdown-menu-item"
            data-inset={inset ? '' : undefined}
            data-variant={variant}
            className={cn(
                itemBase,
                'data-inset:pl-8 data-[variant=destructive]:text-destructive-foreground data-[variant=destructive]:data-highlighted:bg-destructive/10 data-[variant=destructive]:data-highlighted:text-destructive-foreground dark:data-[variant=destructive]:data-highlighted:bg-destructive/40 data-[variant=destructive]:*:[svg]:!text-destructive-foreground',
                className,
            )}
            {...props}
        />
    );
}

function DropdownMenuCheckboxItem({
    className,
    children,
    ...props
}: WithClass<Omit<React.ComponentProps<typeof MenuCheckboxItem>, 'children'>> & { children?: React.ReactNode }) {
    return (
        <MenuCheckboxItem
            data-slot="dropdown-menu-checkbox-item"
            className={cn(itemBase, 'py-1.5 pr-2 pl-8', className)}
            {...props}
        >
            <span className="pointer-events-none absolute left-2 flex size-3.5 items-center justify-center">
                <MenuItemIndicator className="before:content-none">
                    <CheckIcon aria-hidden="true" className="size-4" />
                </MenuItemIndicator>
            </span>
            {children}
        </MenuCheckboxItem>
    );
}

function DropdownMenuRadioItem({
    className,
    children,
    ...props
}: WithClass<Omit<React.ComponentProps<typeof MenuRadioItem>, 'children'>> & { children?: React.ReactNode }) {
    return (
        <MenuRadioItem
            data-slot="dropdown-menu-radio-item"
            className={cn(itemBase, 'py-1.5 pr-2 pl-8', className)}
            {...props}
        >
            <span className="pointer-events-none absolute left-2 flex size-3.5 items-center justify-center">
                <MenuItemIndicator className="before:content-none">
                    <CircleIcon aria-hidden="true" className="size-2 fill-current" />
                </MenuItemIndicator>
            </span>
            {children}
        </MenuRadioItem>
    );
}

function DropdownMenuLabel({
    className,
    inset,
    ...props
}: WithClass<React.ComponentProps<typeof MenuGroupLabel>> & { inset?: boolean }) {
    return (
        <MenuGroupLabel
            data-slot="dropdown-menu-label"
            data-inset={inset ? '' : undefined}
            className={cn('px-2 py-1.5 text-sm font-medium data-inset:pl-8', className)}
            {...props}
        />
    );
}

function DropdownMenuSeparator({ className, ...props }: WithClass<React.ComponentProps<typeof MenuSeparator>>) {
    return (
        <MenuSeparator
            data-slot="dropdown-menu-separator"
            className={cn('bg-border -mx-1 my-1 h-px', className)}
            {...props}
        />
    );
}

function DropdownMenuShortcut({ className, ...props }: WithClass<React.ComponentProps<typeof MenuShortcut>>) {
    return (
        <MenuShortcut
            data-slot="dropdown-menu-shortcut"
            className={cn('text-muted-foreground ml-auto text-xs tracking-widest', className)}
            {...props}
        />
    );
}

function DropdownMenuSubTrigger({
    className,
    inset,
    children,
    ...props
}: WithClass<Omit<React.ComponentProps<typeof MenuSubTrigger>, 'children'>> & {
    inset?: boolean;
    children?: React.ReactNode;
}) {
    return (
        <MenuSubTrigger
            data-slot="dropdown-menu-sub-trigger"
            data-inset={inset ? '' : undefined}
            className={cn(
                'data-highlighted:bg-accent data-highlighted:text-accent-foreground data-open:bg-accent data-open:text-accent-foreground flex cursor-default items-center rounded-sm px-2 py-1.5 text-sm outline-hidden select-none data-inset:pl-8',
                className,
            )}
            {...props}
        >
            {children}
            <ChevronRightIcon aria-hidden="true" className="ml-auto size-4" />
        </MenuSubTrigger>
    );
}

function DropdownMenuSubContent({ className, ...props }: WithClass<React.ComponentProps<typeof MenuSubContent>>) {
    return (
        <MenuSubContent
            data-slot="dropdown-menu-sub-content"
            className={cn(contentClass, 'shadow-lg', className)}
            {...props}
        />
    );
}

export {
    DropdownMenu,
    DropdownMenuTrigger,
    DropdownMenuContent,
    DropdownMenuGroup,
    DropdownMenuLabel,
    DropdownMenuItem,
    DropdownMenuCheckboxItem,
    DropdownMenuRadioGroup,
    DropdownMenuRadioItem,
    DropdownMenuSeparator,
    DropdownMenuShortcut,
    DropdownMenuSub,
    DropdownMenuSubTrigger,
    DropdownMenuSubContent,
};
