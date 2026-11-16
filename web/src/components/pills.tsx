import { motion } from 'motion/react';
import type { ComponentType, ReactNode } from 'react';
import { useEffect, useRef } from 'react';

/*
 * The admin's one segmented control: tabs and either/or filters inside a page
 * slide one motion pill between their segments (the section tabs' pill). A
 * strip wider than the screen scrolls sideways with the active pill centred.
 * Moved here from servers/network-shared.tsx for every list's filters
 * (radianceph#54).
 */

/** Tabs inside a page, with the same sliding pill as the section tabs */
export function Pills<T extends string>({
    id,
    value,
    onChange,
    items,
    label,
}: {
    id: string;
    value: T;
    onChange: (v: T) => void;
    items: {
        value: T;
        title: ReactNode;
        icon?: ComponentType<{ className?: string }>;
        badge?: number;
    }[];
    label: string;
}) {
    const strip = useRef<HTMLDivElement>(null);
    // the active pill centred when the strip scrolls sideways (tablet, phone), without moving the page;
    // again once the web fonts are in (they change the pills' widths)
    useEffect(() => {
        const centre = () => {
            const el = strip.current;
            const on = el?.querySelector<HTMLElement>('[aria-selected="true"]');
            if (!el || !on || el.scrollWidth <= el.clientWidth) return;
            const s = el.getBoundingClientRect();
            const o = on.getBoundingClientRect();
            el.scrollLeft += o.left + o.width / 2 - (s.left + s.width / 2);
        };
        centre();
        void document.fonts?.ready.then(centre);
    }, [value]);

    return (
        <div
            ref={strip}
            role="tablist"
            aria-label={label}
            className="-mx-1 flex h-9 max-w-full gap-0.5 overflow-x-auto rounded-lg bg-muted p-[3px] sm:mx-0 sm:w-fit"
        >
            {items.map((item) => {
                const active = item.value === value;
                const Icon = item.icon;

                return (
                    <button
                        key={item.value}
                        type="button"
                        role="tab"
                        aria-selected={active}
                        onClick={() => onChange(item.value)}
                        className="relative inline-flex shrink-0 items-center rounded-md px-3 text-sm font-medium whitespace-nowrap text-muted-foreground transition-colors hover:text-foreground aria-selected:text-foreground"
                    >
                        {active && (
                            <motion.span
                                layoutId={`${id}-pill`}
                                className="absolute inset-0 rounded-md bg-background shadow-sm dark:bg-neutral-700"
                                transition={{
                                    type: 'spring',
                                    bounce: 0.15,
                                    duration: 0.35,
                                }}
                            />
                        )}
                        <span className="relative inline-flex items-center gap-1.5">
                            {Icon && <Icon className="size-4 shrink-0" />}
                            {item.title}
                            {!!item.badge && (
                                <span className="rounded-full bg-amber-500 px-1.5 text-[0.65rem] font-bold text-[#1b1d21]">
                                    {item.badge}
                                </span>
                            )}
                        </span>
                    </button>
                );
            })}
        </div>
    );
}
