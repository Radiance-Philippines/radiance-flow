import {
    Drawer,
    DrawerBackdrop,
    DrawerClose,
    DrawerContent,
    DrawerDescription,
    DrawerTitle,
    DrawerTrigger,
} from '@ui-sdk/react/drawer';
import { XIcon } from 'lucide-react';
import * as React from 'react';

import { asChildProps } from '@/components/ui/as-child';
import { cn } from '@/lib/utils';

type Side = 'top' | 'right' | 'bottom' | 'left';
type WithClass<T> = Omit<T, 'className'> & { className?: string };

const SheetSide = React.createContext<Side>('right');

/** A UI SDK Drawer; the edge it comes from is the `side` prop here (right unless told). */
function Sheet({
    side = 'right',
    ...props
}: Omit<React.ComponentProps<typeof Drawer>, 'side'> & { side?: Side }) {
    return (
        <SheetSide.Provider value={side}>
            <Drawer side={side} {...props} />
        </SheetSide.Provider>
    );
}

function SheetTrigger({
    asChild,
    children,
    ...props
}: React.ComponentProps<typeof DrawerTrigger> & { asChild?: boolean }) {
    return <DrawerTrigger data-slot="sheet-trigger" {...props} {...asChildProps(asChild, children)} />;
}

function SheetClose(props: React.ComponentProps<typeof DrawerClose>) {
    return <DrawerClose data-slot="sheet-close" {...props} />;
}

const sideClass: Record<Side, string> = {
    right: 'h-full w-3/4 border-l sm:max-w-sm',
    left: 'h-full w-3/4 border-r sm:max-w-sm',
    top: 'h-auto w-full border-b',
    bottom: 'h-auto w-full border-t',
};

function SheetContent({
    className,
    children,
    showClose = true,
    ...props
}: WithClass<Omit<React.ComponentProps<typeof DrawerContent>, 'children'>> & {
    children?: React.ReactNode;
    showClose?: boolean;
}) {
    const side = React.useContext(SheetSide);

    return (
        <>
            <DrawerBackdrop
                data-slot="sheet-overlay"
                className="fixed inset-0 z-50 bg-black/80 transition-opacity duration-300 data-ending-style:opacity-0 data-starting-style:opacity-0 motion-reduce:transition-none"
            />
            <DrawerContent
                data-slot="sheet-content"
                className={cn('flex flex-col gap-4 bg-background shadow-lg', sideClass[side], className)}
                {...props}
            >
                {children}
                {showClose && (
                <DrawerClose
                    aria-label="Close"
                    className="absolute top-4 right-4 rounded-xs opacity-70 ring-offset-background transition-opacity hover:opacity-100 focus:ring-2 focus:ring-ring focus:ring-offset-2 focus:outline-hidden disabled:pointer-events-none"
                >
                    <XIcon aria-hidden="true" className="size-4" />
                </DrawerClose>
                )}
            </DrawerContent>
        </>
    );
}

function SheetHeader({ className, ...props }: React.ComponentProps<'div'>) {
    return <div data-slot="sheet-header" className={cn('flex flex-col gap-1.5 p-4', className)} {...props} />;
}

function SheetFooter({ className, ...props }: React.ComponentProps<'div'>) {
    return <div data-slot="sheet-footer" className={cn('mt-auto flex flex-col gap-2 p-4', className)} {...props} />;
}

function SheetTitle({ className, ...props }: WithClass<React.ComponentProps<typeof DrawerTitle>>) {
    return <DrawerTitle data-slot="sheet-title" className={cn('font-semibold text-foreground', className)} {...props} />;
}

function SheetDescription({ className, ...props }: WithClass<React.ComponentProps<typeof DrawerDescription>>) {
    return (
        <DrawerDescription
            data-slot="sheet-description"
            className={cn('text-sm text-muted-foreground', className)}
            {...props}
        />
    );
}

export { Sheet, SheetTrigger, SheetClose, SheetContent, SheetHeader, SheetFooter, SheetTitle, SheetDescription };
