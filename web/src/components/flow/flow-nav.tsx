import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useLocation } from 'react-router';
import { Link } from '@/components/link';
import {
    Activity,
    BellRing,
    CalendarClock,
    Cpu,
    FolderGit2,
    GitBranch,
    KeyRound,
    LayoutDashboard,
    ListChecks,
    Radio,
    Webhook,
} from 'lucide-react';
import { motion } from 'motion/react';
import flow from '@/lib/routes';
import { cn } from '@/lib/utils';

const items = [
    {
        title: 'Overview',
        href: flow.overview(),
        icon: LayoutDashboard,
        exact: true,
    },
    { title: 'Jobs', href: flow.jobs.index(), icon: ListChecks },
    { title: 'Pipelines', href: flow.pipelines.index(), icon: GitBranch },
    { title: 'Repositories', href: flow.repositories.index(), icon: FolderGit2 },
    { title: 'Schedules', href: flow.schedules.index(), icon: CalendarClock },
    { title: 'Webhooks', href: flow.webhooks.index(), icon: Webhook },
    { title: 'Alerts', href: flow.alerts.index(), icon: BellRing },
    { title: 'Secrets and variables', href: flow.secrets.index(), icon: KeyRound },
    { title: 'Events', href: flow.events(), icon: Radio },
    { title: 'Runners', href: flow.runners.index(), icon: Cpu },
    { title: 'Live lines', href: flow.liveLines(), icon: Activity },
];

/**
 * The Flow section's screens, as one row of tabs under the heading (the Servers section's pattern). A row wider than
 * the screen scrolls sideways: the active tab is brought into view (centred, without moving the page, the way the
 * Pills strip does it) and a soft fade on the edge that has more tabs behind it says there is more.
 */
/** Each page draws its own nav: where the strip was scrolled to is kept here so tabs don't jump from page to page */
let keptScroll = 0;
const FADE = 28;

export function FlowNav() {
    const { pathname } = useLocation();
    const strip = useRef<HTMLElement>(null);
    const [more, setMore] = useState({ left: false, right: false });

    const edges = useCallback(() => {
        const el = strip.current;

        if (!el) {
            return;
        }

        keptScroll = el.scrollLeft;

        const left = el.scrollLeft > 4;
        const right = el.scrollLeft + el.clientWidth < el.scrollWidth - 4;

        setMore((m) => (m.left === left && m.right === right ? m : { left, right }));
    }, []);

    // back where the strip was on the last page, before anything is painted
    useLayoutEffect(() => {
        if (strip.current) {
            strip.current.scrollLeft = keptScroll;
        }
    }, []);

    useEffect(() => {
        // only when the active tab is hidden (or under an edge fade): by the least that shows it
        const reveal = () => {
            const el = strip.current;
            const on = el?.querySelector<HTMLElement>('[aria-current="page"]');

            if (el && on && el.scrollWidth > el.clientWidth) {
                const s = el.getBoundingClientRect();
                const o = on.getBoundingClientRect();
                const behind = s.left + FADE - o.left;
                const beyond = o.right - (s.right - FADE);

                if (behind > 0) {
                    el.scrollLeft -= behind;
                } else if (beyond > 0) {
                    el.scrollLeft += beyond;
                }
            }

            edges();
        };

        reveal();
        void document.fonts?.ready.then(reveal);
        window.addEventListener('resize', edges);

        return () => window.removeEventListener('resize', edges);
    }, [pathname, edges]);

    return (
        <nav
            ref={strip}
            aria-label="Flow"
            onScroll={edges}
            data-more-left={more.left || undefined}
            data-more-right={more.right || undefined}
            className={cn(
                '-mx-1 flex max-w-full gap-1 overflow-x-auto rounded-lg bg-muted p-1 sm:mx-0 sm:w-fit',
                more.left && more.right && '[mask-image:linear-gradient(to_right,transparent,#000_1.5rem,#000_calc(100%-1.5rem),transparent)]',
                more.left && !more.right && '[mask-image:linear-gradient(to_right,transparent,#000_1.5rem)]',
                !more.left && more.right && '[mask-image:linear-gradient(to_left,transparent,#000_1.5rem)]',
            )}
        >
            {items.map((item) => {
                const active = item.exact
                    ? pathname === item.href
                    : pathname === item.href || pathname.startsWith(`${item.href}/`)
                      || (item.href === '/pipelines' && pathname.startsWith('/runs'));
                const Icon = item.icon;

                return (
                    <Link
                        key={item.title}
                        href={item.href}
                        aria-current={active ? 'page' : undefined}
                        className="relative shrink-0 rounded-md px-3 py-1.5 text-sm font-medium whitespace-nowrap text-muted-foreground transition-colors hover:text-foreground aria-[current=page]:text-foreground"
                    >
                        {active && (
                            <motion.span
                                layoutId="flow-nav-pill"
                                className="absolute inset-0 rounded-md bg-background shadow-sm dark:bg-neutral-700"
                                transition={{
                                    type: 'spring',
                                    bounce: 0.15,
                                    duration: 0.35,
                                }}
                            />
                        )}
                        <span className="relative flex items-center gap-1.5">
                            <Icon className="size-4" />
                            {item.title}
                        </span>
                    </Link>
                );
            })}
        </nav>
    );
}
