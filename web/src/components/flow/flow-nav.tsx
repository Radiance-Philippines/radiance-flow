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

/** The Flow section's screens, as one row of tabs under the heading (the Servers section's pattern). */
export function FlowNav() {
    const { pathname } = useLocation();

    return (
        <nav
            aria-label="Flow"
            className="-mx-1 flex max-w-full gap-1 overflow-x-auto rounded-lg bg-muted p-1 sm:mx-0 sm:w-fit"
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
