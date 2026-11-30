import { LayoutDashboard, SquareKanban, Workflow, type LucideIcon } from 'lucide-react';

export type AppId = 'admin' | 'flow' | 'board';

export type RadianceApp = { id: AppId; label: string; href: string; icon: LucideIcon };

/** The Radiance apps the launcher in the top bar jumps between, in this order (the same list is in Admin and Board) */
export const APPS: readonly RadianceApp[] = [
    { id: 'admin', label: 'Admin', href: 'https://admin.radianceph.com/', icon: LayoutDashboard },
    { id: 'flow', label: 'Flow', href: 'https://flow.radianceph.com/', icon: Workflow },
    { id: 'board', label: 'Board', href: 'https://board.radianceph.com/', icon: SquareKanban },
];

/** The app this build is */
export const CURRENT_APP: AppId = 'flow';
