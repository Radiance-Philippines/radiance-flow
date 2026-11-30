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
    Workflow,
    type LucideIcon,
} from 'lucide-react';
import { useLocation } from 'react-router';
import { Link } from '@/components/link';
import { NavUser } from '@/components/nav-user';
import {
    Sidebar,
    SidebarContent,
    SidebarFooter,
    SidebarGroup,
    SidebarGroupLabel,
    SidebarHeader,
    SidebarMenu,
    SidebarMenuButton,
    SidebarMenuItem,
    useSidebar,
} from '@/components/ui/sidebar';
import flow from '@/lib/routes';

export type NavItem = { title: string; href: string; icon: LucideIcon; exact?: boolean };

/** Flow's screens, in the order the tab bar had them */
export const NAV_ITEMS: readonly NavItem[] = [
    { title: 'Overview', href: flow.overview(), icon: LayoutDashboard, exact: true },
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

/** Is this screen the one at `pathname`? A run belongs to Pipelines. */
export function isActive(item: NavItem, pathname: string): boolean {
    return item.exact
        ? pathname === item.href
        : pathname === item.href ||
              pathname.startsWith(`${item.href}/`) ||
              (item.href === '/pipelines' && pathname.startsWith('/runs'));
}

/** The nav item for an address (the header's page name); a run is shown under Pipelines */
export function currentItem(pathname: string): NavItem | undefined {
    return NAV_ITEMS.find((item) => isActive(item, pathname));
}

function NavMain() {
    const { pathname } = useLocation();
    const { isMobile, setOpenMobile } = useSidebar();

    return (
        <SidebarGroup className="px-2 py-0">
            <SidebarGroupLabel>Flow</SidebarGroupLabel>
            <SidebarMenu>
                {NAV_ITEMS.map((item) => {
                    const active = isActive(item, pathname);
                    const Icon = item.icon;

                    return (
                        <SidebarMenuItem key={item.title}>
                            <SidebarMenuButton asChild isActive={active} tooltip={{ children: item.title }}>
                                <Link
                                    href={item.href}
                                    aria-current={active ? 'page' : undefined}
                                    onClick={() => isMobile && setOpenMobile(false)}
                                >
                                    <Icon />
                                    <span>{item.title}</span>
                                </Link>
                            </SidebarMenuButton>
                        </SidebarMenuItem>
                    );
                })}
            </SidebarMenu>
        </SidebarGroup>
    );
}

export function AppSidebar() {
    return (
        <Sidebar collapsible="icon" variant="inset">
            <SidebarHeader>
                <SidebarMenu>
                    <SidebarMenuItem>
                        <SidebarMenuButton size="lg" asChild tooltip={{ children: 'Radiance Flow' }}>
                            <Link href="/">
                                <span className="grid size-8 shrink-0 place-items-center rounded-xl bg-[#f38a35] text-[#1b1d21]">
                                    <Workflow className="size-4" />
                                </span>
                                <span className="grid flex-1 text-left text-sm leading-tight">
                                    <span className="truncate font-semibold">Radiance Flow</span>
                                    <span className="truncate text-xs text-muted-foreground">
                                        Jobs, pipelines and runners
                                    </span>
                                </span>
                            </Link>
                        </SidebarMenuButton>
                    </SidebarMenuItem>
                </SidebarMenu>
            </SidebarHeader>

            <SidebarContent>
                <nav aria-label="Flow">
                    <NavMain />
                </nav>
            </SidebarContent>

            <SidebarFooter>
                <NavUser />
            </SidebarFooter>
        </Sidebar>
    );
}
