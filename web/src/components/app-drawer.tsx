import { Popover, PopoverContent, PopoverTitle, PopoverTrigger } from '@ui-sdk/react/popover';
import { Toolbar, ToolbarButton, ToolbarLink } from '@ui-sdk/react/toolbar';
import { Tooltip, TooltipContent, TooltipTrigger } from '@ui-sdk/react/tooltip';
import { LayoutGrid } from 'lucide-react';
import { APPS, CURRENT_APP, type AppId } from '@/lib/apps';

const tile =
    'flex flex-col items-center gap-1.5 rounded-2xl p-2 text-xs font-medium outline-none transition-colors hover:bg-accent focus-visible:ring-[3px] focus-visible:ring-ring/50 motion-reduce:transition-none';
const iconBox =
    'grid size-11 place-items-center rounded-2xl border bg-muted text-foreground [&_svg]:size-5 [&_svg]:shrink-0';

/** The Apps button in the top bar: a popover with a tile for each Radiance app; the app you are in is marked, the others open in this tab */
export function AppDrawer({ current = CURRENT_APP }: { current?: AppId }) {
    return (
        <Popover>
            <Tooltip>
                <TooltipTrigger
                    render={<PopoverTrigger />}
                    aria-label="Apps"
                    data-slot="app-drawer-trigger"
                    className="inline-flex size-9 shrink-0 items-center justify-center rounded-xl border bg-background text-foreground outline-none transition-colors hover:bg-accent focus-visible:ring-[3px] focus-visible:ring-ring/50 motion-reduce:transition-none"
                >
                    <LayoutGrid className="size-4" aria-hidden="true" />
                </TooltipTrigger>
                <TooltipContent className="z-50 rounded-lg bg-foreground px-2 py-1 text-xs text-background">Apps</TooltipContent>
            </Tooltip>
            <PopoverContent
                align="end"
                sideOffset={8}
                collisionPadding={8}
                data-slot="app-drawer"
                className="z-50 w-72 max-w-[calc(100vw-1rem)] rounded-2xl border bg-popover p-3 text-popover-foreground shadow-md outline-none transition-[opacity,scale] duration-150 data-ending-style:scale-95 data-ending-style:opacity-0 data-starting-style:scale-95 data-starting-style:opacity-0 motion-reduce:transition-none"
            >
                <PopoverTitle className="sr-only">Radiance apps</PopoverTitle>
                <Toolbar aria-label="Radiance apps" className="grid grid-cols-3 gap-1">
                    {APPS.map((app) => {
                        const Icon = app.icon;
                        const body = (
                            <>
                                <span className={iconBox}>
                                    <Icon aria-hidden="true" />
                                </span>
                                {app.label}
                            </>
                        );

                        return app.id === current ? (
                            <ToolbarButton
                                key={app.id}
                                aria-current="page"
                                data-app={app.id}
                                className={`${tile} bg-muted/60 ring-2 ring-ring/40`}
                            >
                                {body}
                            </ToolbarButton>
                        ) : (
                            <ToolbarLink key={app.id} href={app.href} data-app={app.id} className={tile}>
                                {body}
                            </ToolbarLink>
                        );
                    })}
                </Toolbar>
            </PopoverContent>
        </Popover>
    );
}
