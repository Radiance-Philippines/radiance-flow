import { Skeleton } from '@/components/ui/skeleton';
import { useIsMobile } from '@/hooks/use-mobile';

/**
 * What the shared DataTable shows while its rows are on their way (a deferred
 * prop): the toolbar, a header and rows of pulsing bars, and the footer, so
 * the page keeps its shape. Phones get card-shaped bars, as the list will be
 * cards there. Ported from store-react's DataTableSkeleton (radianceph#54).
 */
export function DataTableSkeleton({
    columns = 5,
    rows = 8,
    search = true,
}: {
    columns?: number;
    rows?: number;
    search?: boolean;
}) {
    const mobile = useIsMobile();

    return (
        <div
            className="flex min-w-0 flex-col gap-3"
            data-testid="datatable-skeleton"
            aria-busy="true"
            aria-label="Loading"
        >
            {search && (
                <div className="flex items-center gap-2">
                    <Skeleton className="h-9 w-full max-w-xs" />
                </div>
            )}

            {mobile ? (
                <div className="flex flex-col gap-2">
                    {Array.from({ length: Math.min(rows, 5) }).map((_, i) => (
                        <div
                            key={i}
                            className="flex flex-col gap-2 rounded-xl border p-3"
                        >
                            <Skeleton className="h-4 w-2/3" />
                            <Skeleton className="h-3 w-1/2" />
                        </div>
                    ))}
                </div>
            ) : (
                <div className="overflow-clip rounded-xl border bg-card">
                    <div className="flex gap-4 border-b px-4 py-3.5">
                        {Array.from({ length: columns }).map((_, i) => (
                            <Skeleton key={i} className="h-4 flex-1" />
                        ))}
                    </div>
                    {Array.from({ length: rows }).map((_, row) => (
                        <div
                            key={row}
                            className="flex items-center gap-4 border-b px-4 py-4 last:border-0"
                        >
                            {Array.from({ length: columns }).map((_, col) => (
                                <Skeleton
                                    key={col}
                                    className="h-4 flex-1"
                                    style={{
                                        animationDelay: `${(row + col) * 0.04}s`,
                                    }}
                                />
                            ))}
                        </div>
                    ))}
                </div>
            )}

            <div className="flex items-center justify-between gap-4">
                <Skeleton className="h-4 w-40" />
                <Skeleton className="h-8 w-56" />
            </div>
        </div>
    );
}
