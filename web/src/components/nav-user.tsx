import { ChevronsUpDown, LogOut, ShieldCheck } from 'lucide-react';
import { useState } from 'react';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuGroup,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem, useSidebar } from '@/components/ui/sidebar';
import { useMe } from '@/lib/page-data';
import { signOut } from '@/lib/session';

const initials = (name: string): string =>
    name
        .split(/\s+/)
        .filter(Boolean)
        .slice(0, 2)
        .map((w) => w[0]?.toUpperCase())
        .join('') || '?';

function Who({ name, role, test }: { name: string; role: string; test?: boolean }) {
    return (
        <>
            <span className="grid size-8 shrink-0 place-items-center overflow-hidden rounded-full bg-neutral-200 text-xs font-medium text-black dark:bg-neutral-700 dark:text-white">
                {initials(name)}
            </span>
            <span className="grid flex-1 text-left text-sm leading-tight">
                <span className="truncate font-medium">{name}</span>
                <span
                    className="inline-flex items-center gap-1 text-xs text-muted-foreground"
                    data-test={test ? 'role' : undefined}
                >
                    <ShieldCheck className="size-3" />
                    {role}
                </span>
            </span>
        </>
    );
}

/** Who you are (name and role) at the foot of the sidebar; its menu has Sign out */
export function NavUser() {
    const me = useMe();
    const { state, isMobile } = useSidebar();
    const [busy, setBusy] = useState(false);

    if (!me) {
        return null;
    }

    const role = me.role === 'owner' ? 'Owner' : 'Staff';

    return (
        <SidebarMenu data-test="who">
            <SidebarMenuItem>
                <DropdownMenu>
                    <DropdownMenuTrigger
                        render={
                            <SidebarMenuButton
                                size="lg"
                                className="group text-sidebar-accent-foreground data-open:bg-sidebar-accent"
                                data-test="sidebar-menu-button"
                                aria-label={`${me.name}, ${role}`}
                            />
                        }
                    >
                        <Who name={me.name} role={role} test />
                        <ChevronsUpDown className="ml-auto size-4" />
                    </DropdownMenuTrigger>
                    <DropdownMenuContent
                        className="w-(--anchor-width) min-w-56 rounded-lg"
                        align="end"
                        side={isMobile ? 'top' : state === 'collapsed' ? 'right' : 'top'}
                    >
                        <DropdownMenuGroup>
<DropdownMenuLabel className="p-0 font-normal">
                            <div className="flex items-center gap-2 px-1 py-1.5 text-left text-sm">
                                <Who name={me.name} role={role} />
                            </div>
                        </DropdownMenuLabel>
</DropdownMenuGroup>
                        <DropdownMenuSeparator />
                        <DropdownMenuItem
                            disabled={busy}
                            onClick={() => {
                                setBusy(true);
                                void signOut();
                            }}
                        >
                            <LogOut /> Sign out
                        </DropdownMenuItem>
                    </DropdownMenuContent>
                </DropdownMenu>
            </SidebarMenuItem>
        </SidebarMenu>
    );
}
