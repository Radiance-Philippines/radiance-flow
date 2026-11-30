import {
    Dialog,
    DialogBackdrop,
    DialogClose as SdkDialogClose,
    DialogContent as SdkDialogContent,
    DialogDescription as SdkDialogDescription,
    DialogTitle as SdkDialogTitle,
    DialogTrigger as SdkDialogTrigger,
} from '@ui-sdk/react/dialog';
import { XIcon } from 'lucide-react';
import * as React from 'react';

import { asChildProps } from '@/components/ui/as-child';
import { cn } from '@/lib/utils';

type WithClass<T> = Omit<T, 'className'> & { className?: string };
type WithAsChild<T> = T & { asChild?: boolean };

function DialogTrigger({ asChild, children, ...props }: WithAsChild<React.ComponentProps<typeof SdkDialogTrigger>>) {
    return <SdkDialogTrigger data-slot="dialog-trigger" {...props} {...asChildProps(asChild, children)} />;
}

function DialogClose({ asChild, children, ...props }: WithAsChild<React.ComponentProps<typeof SdkDialogClose>>) {
    return <SdkDialogClose data-slot="dialog-close" {...props} {...asChildProps(asChild, children)} />;
}

function DialogContent({
    className,
    children,
    ...props
}: WithClass<Omit<React.ComponentProps<typeof SdkDialogContent>, 'children'>> & { children?: React.ReactNode }) {
    return (
        <>
            <DialogBackdrop
                data-slot="dialog-overlay"
                className="fixed inset-0 z-50 bg-black/80 transition-opacity duration-200 data-ending-style:opacity-0 data-starting-style:opacity-0 motion-reduce:transition-none"
            />
            <SdkDialogContent
                data-slot="dialog-content"
                className={cn(
                    'fixed top-1/2 left-1/2 z-50 m-0 grid w-full max-w-[calc(100%-2rem)] -translate-x-1/2 -translate-y-1/2 gap-4 rounded-lg border bg-background p-6 text-foreground shadow-lg transition-[opacity,scale] duration-200 data-ending-style:scale-95 data-ending-style:opacity-0 data-starting-style:scale-95 data-starting-style:opacity-0 motion-reduce:transition-none sm:max-w-lg',
                    className,
                )}
                {...props}
            >
                {children}
                <SdkDialogClose
                    aria-label="Close"
                    className="absolute top-4 right-4 rounded-xs opacity-70 ring-offset-background transition-opacity hover:opacity-100 focus:ring-2 focus:ring-ring focus:ring-offset-2 focus:outline-hidden disabled:pointer-events-none [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4"
                >
                    <XIcon aria-hidden="true" />
                </SdkDialogClose>
            </SdkDialogContent>
        </>
    );
}

function DialogHeader({ className, ...props }: React.ComponentProps<'div'>) {
    return (
        <div
            data-slot="dialog-header"
            className={cn('flex flex-col gap-2 text-center sm:text-left', className)}
            {...props}
        />
    );
}

function DialogFooter({ className, ...props }: React.ComponentProps<'div'>) {
    return (
        <div
            data-slot="dialog-footer"
            className={cn('flex flex-col-reverse gap-2 sm:flex-row sm:justify-end', className)}
            {...props}
        />
    );
}

function DialogTitle({ className, ...props }: WithClass<React.ComponentProps<typeof SdkDialogTitle>>) {
    return (
        <SdkDialogTitle
            data-slot="dialog-title"
            className={cn('text-lg leading-none font-semibold', className)}
            {...props}
        />
    );
}

function DialogDescription({
    className,
    asChild,
    children,
    ...props
}: WithAsChild<WithClass<React.ComponentProps<typeof SdkDialogDescription>>>) {
    return (
        <SdkDialogDescription
            data-slot="dialog-description"
            className={cn('text-sm text-muted-foreground', className)}
            {...props}
            {...asChildProps(asChild, children)}
        />
    );
}

export {
    Dialog,
    DialogClose,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
    DialogTrigger,
};
