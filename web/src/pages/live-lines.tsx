import type { ColumnDef } from '@tanstack/react-table';
import { Activity, Layers } from 'lucide-react';
import { DataTable } from '@/components/data-table';
import {
    Boundary,
    fAgo,
    fCount,
    FlowShell,
    TilesSkeleton,
    useFlowLive,
} from '@/components/flow/flow-ui';
import type { Answer, LiveLine, Paged } from '@/components/flow/types';
import { cn } from '@/lib/utils';

type Data = { lines: Paged<LiveLine>; total: number; cap: number };

const COLUMNS: ColumnDef<LiveLine>[] = [
    { id: 'app', accessorKey: 'app', header: 'App', enableSorting: true },
    { id: 'topic', accessorKey: 'topic', header: 'Topic', enableSorting: true },
    {
        id: 'key',
        accessorKey: 'key',
        header: 'Shop (key)',
        enableSorting: true,
    },
    {
        id: 'lines',
        accessorKey: 'lines',
        header: 'Lines',
        enableSorting: true,
        cell: ({ row }) => fCount(row.original.lines),
    },
    {
        id: 'people',
        accessorKey: 'people',
        header: 'People',
        enableSorting: true,
        cell: ({ row }) => fCount(row.original.people),
    },
    {
        id: 'buffered',
        accessorKey: 'buffered',
        header: 'Buffered',
        enableSorting: true,
        cell: ({ row }) => fCount(row.original.buffered),
    },
    {
        id: 'lastOffset',
        header: 'Last offset',
        cell: ({ row }) => fCount(Number(row.original.lastOffset)),
    },
    {
        id: 'lastAt',
        accessorKey: 'lastAt',
        header: 'Last event',
        enableSorting: true,
        cell: ({ row }) => fAgo(row.original.lastAt),
    },
];

export default function FlowLiveLines({ data }: { data?: Answer<Data> }) {
    useFlowLive(['flow.lines'], { only: ['data'] });

    return (
        <FlowShell
            title="Live lines"
            description="The POS screens connected through Flow, per app, topic and shop. Refreshes every 5 seconds."
        >
            <Boundary data={data} skeleton={<TilesSkeleton tiles={2} />}>
                {({ lines, total, cap }) => {
                    const share =
                        cap > 0 ? Math.min(100, (total / cap) * 100) : 0;

                    return (
                        <>
                            <div
                                className="flex flex-col gap-2 rounded-xl border bg-card p-4"
                                data-test="lines-cap"
                            >
                                <p className="flex items-center gap-2 text-sm font-medium">
                                    <Layers className="size-4" />{' '}
                                    {fCount(total)} of{' '}
                                    {cap > 0 ? fCount(cap) : 'no cap'} lines in
                                    use
                                </p>
                                <div
                                    className="h-2 overflow-hidden rounded-full bg-muted"
                                    role="progressbar"
                                    aria-valuenow={Math.round(share)}
                                    aria-valuemin={0}
                                    aria-valuemax={100}
                                >
                                    <div
                                        className={cn(
                                            'h-full rounded-full',
                                            share > 85
                                                ? 'bg-red-600'
                                                : share > 60
                                                  ? 'bg-amber-500'
                                                  : 'bg-green-600',
                                        )}
                                        style={{ width: `${share}%` }}
                                    />
                                </div>
                            </div>
                            <DataTable
                                page={lines}
                                only={['data']}
                                columns={COLUMNS}
                                getRowId={(l) => `${l.app}/${l.topic}/${l.key}`}
                                searchPlaceholder="Search app, topic or shop…"
                                noun={['shop line', 'shop lines']}
                                empty={
                                    <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                                        <Activity className="size-8" />
                                        <p className="font-medium text-foreground">
                                            No live lines
                                        </p>
                                        <p>
                                            No shop screen is connected right
                                            now.
                                        </p>
                                    </div>
                                }
                                renderCard={(l) => (
                                    <div className="flex flex-col gap-1 rounded-xl border bg-card p-3 text-sm">
                                        <span className="font-medium">
                                            {l.key}
                                        </span>
                                        <span className="text-xs text-muted-foreground">
                                            {l.app} · {l.topic} · {l.lines}{' '}
                                            lines · {l.people} people ·{' '}
                                            {l.buffered} buffered
                                        </span>
                                    </div>
                                )}
                            />
                        </>
                    );
                }}
            </Boundary>
        </FlowShell>
    );
}
