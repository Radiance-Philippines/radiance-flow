import { ChevronRight } from 'lucide-react';
import { useLocation } from 'react-router';
import { AppDrawer } from '@/components/app-drawer';
import { currentItem } from '@/components/app-sidebar';
import { SidebarTrigger } from '@/components/ui/sidebar';

/** The bar over the page: the sidebar toggle, where you are, the Apps launcher */
export function AppSidebarHeader() {
    const { pathname } = useLocation();
    const here = currentItem(pathname);

    return (
        <header className="flex h-16 shrink-0 items-center gap-2 border-b border-sidebar-border/50 px-6 transition-[width,height] ease-linear motion-reduce:transition-none group-has-data-[collapsible=icon]/sidebar-wrapper:h-12 md:px-4">
            <div className="flex min-w-0 items-center gap-2">
                <SidebarTrigger className="-ml-1" />
                <nav aria-label="Breadcrumb" className="min-w-0">
                    <ol className="flex items-center gap-1.5 text-sm text-muted-foreground">
                        <li className="hidden sm:block">Flow</li>
                        {here && (
                            <>
                                <li aria-hidden="true" className="hidden sm:block">
                                    <ChevronRight className="size-3.5" />
                                </li>
                                <li className="truncate font-medium text-foreground" aria-current="page">
                                    {here.title}
                                </li>
                            </>
                        )}
                    </ol>
                </nav>
            </div>
            <div className="ml-auto flex items-center gap-1">
                <AppDrawer />
            </div>
        </header>
    );
}
