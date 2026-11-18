import type { ColumnDef } from '@tanstack/react-table';
import {
    BellRing,
    CheckCircle2,
    CircleSlash,
    Cpu,
    Gauge,
    Hourglass,
    Layers,
    List,
    Lock,
    PlayCircle,
    Radio,
    TimerReset,
    TriangleAlert,
    XCircle,
} from 'lucide-react';
import type { ComponentType } from 'react';
import { useEffect, useState } from 'react';
import { useLocation } from 'react-router';
import { DataTable } from '@/components/data-table';
import { AlertActions, AlertSheet } from '@/components/flow/alert-detail';
import {
    Boundary,
    fAgo,
    fCount,
    fDuration,
    FlowShell,
    StateBadge,
    TilesSkeleton,
    useFlowLive,
    useOwner,
} from '@/components/flow/flow-ui';
import type {
    Alert,
    MetricPoint,
    Overview,
    QueueStat,
} from '@/components/flow/types';
import { num } from '@/components/flow/types';
import { EmptyState } from '@/components/network-ui';
import { LineChart, SERIES_COLORS } from '@/components/chart';
import { uptime } from '@/components/radiance';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { kindOf, plainMessage, QUEUE_PARAM } from '@/lib/alerts';
import { cn } from '@/lib/utils';
import type { Answer } from '@/components/flow/types';

type Data = { overview: Overview; metrics: MetricPoint[]; alerts: Alert[] };

function Tile({
    icon: Icon,
    label,
    value,
    hint,
    tone,
}: {
    icon: ComponentType<{ className?: string }>;
    label: string;
    value: string;
    hint?: string;
    tone?: 'bad' | 'warn';
}) {
    return (
        <div
            className="flex min-w-0 flex-col gap-1 rounded-xl border bg-card p-4"
            data-test={`tile-${label.toLowerCase().replaceAll(' ', '-')}`}
        >
            <span className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                <Icon className="size-4" /> {label}
            </span>
            <span
                className={cn(
                    'truncate text-2xl font-semibold tabular-nums',
                    tone === 'bad' && 'text-red-600 dark:text-red-400',
                    tone === 'warn' && 'text-amber-600 dark:text-amber-400',
                )}
            >
                {value}
            </span>
            {hint && (
                <span className="truncate text-xs text-muted-foreground">
                    {hint}
                </span>
            )}
        </div>
    );
}

const QUEUE_COLUMNS: ColumnDef<QueueStat>[] = [
    { id: 'name', accessorKey: 'name', header: 'Queue', enableSorting: true },
    {
        id: 'pending',
        header: 'Pending',
        accessorFn: (q) => num(q.pending),
        enableSorting: true,
        cell: ({ row }) => fCount(num(row.original.pending)),
    },
    {
        id: 'running',
        header: 'Running',
        accessorFn: (q) => num(q.running),
        enableSorting: true,
        cell: ({ row }) => fCount(num(row.original.running)),
    },
    {
        id: 'delayed',
        header: 'Delayed',
        accessorFn: (q) => num(q.delayed),
        enableSorting: true,
        cell: ({ row }) => fCount(num(row.original.delayed)),
    },
    {
        id: 'wait',
        header: 'Longest wait',
        accessorFn: (q) => num(q.longestWaitMs),
        enableSorting: true,
        cell: ({ row }) => {
            const wait = num(row.original.longestWaitMs);
            const limit = num(row.original.waitAlertS) * 1000;

            return (
                <span
                    className={cn(
                        limit > 0 &&
                            wait > limit &&
                            'font-semibold text-red-600',
                    )}
                >
                    {wait > 0 ? fDuration(wait) : '—'}
                </span>
            );
        },
    },
    {
        id: 'state',
        header: 'State',
        accessorFn: (q) => (q.paused ? 'paused' : 'running'),
        cell: ({ row }) => (
            <StateBadge state={row.original.paused ? 'PAUSED' : 'RUNNING'} />
        ),
    },
];

/** The last hour's finished jobs per minute, one line per queue */
function Throughput({ points }: { points: MetricPoint[] }) {
    // every minute of the hour (a quiet minute is a zero), so the axis is the hour, not just the busy minutes
    const end = Math.floor(Date.now() / 60_000) * 60;
    const minutes = Array.from({ length: 60 }, (_, i) => end - (59 - i) * 60);
    const names = [...new Set(points.map((p) => p.name ?? 'all'))];

    if (points.length === 0) {
        return (
            <EmptyState icon={Gauge} title="No jobs finished in the last hour">
                The chart fills in as queues finish jobs.
            </EmptyState>
        );
    }

    const series = names.map((name, i) => ({
        name,
        color: SERIES_COLORS[i % SERIES_COLORS.length],
        values: minutes.map((m) =>
            points
                .filter(
                    (p) =>
                        (p.name ?? 'all') === name &&
                        Math.floor(Math.floor(num(p.at) / 1000) / 60) * 60 === m,
                )
                .reduce((sum, p) => sum + num(p.count), 0),
        ),
    }));

    return (
        <div
            className="flex flex-col gap-2 rounded-xl border bg-card p-4"
            data-test="throughput"
        >
            <LineChart
                title="Jobs finished per minute, last hour"
                t={minutes}
                span={60}
                series={series}
                format={(v) => `${Math.round(v)}`}
            />
        </div>
    );
}

const SHOWN = 5;

const ALERT_COLUMNS: ColumnDef<Alert>[] = [
    {
        id: 'kind',
        header: 'Alert',
        cell: ({ row: { original: a } }) => (
            <div className="flex min-w-0 flex-col">
                <span className="font-medium">{kindOf(a.kind).label}</span>
                <span className="text-xs text-muted-foreground">{a.subject}</span>
            </div>
        ),
    },
    {
        id: 'message',
        header: 'What happened',
        cell: ({ row: { original: a } }) => (
            <span className="block text-sm break-words whitespace-normal text-muted-foreground">
                {plainMessage(a.message)}
            </span>
        ),
    },
    {
        id: 'at',
        header: 'When',
        cell: ({ row: { original: a } }) => <span className="whitespace-nowrap">{fAgo(a.at)}</span>,
    },
    {
        id: 'close',
        header: '',
        cell: ({ row: { original: a } }) => <AlertActions alert={a} />,
    },
];

/** Staff see Close switched off; this says why in words anyone can read (a hover title is not enough on a phone) */
function OwnerNote() {
    if (useOwner()) {
        return null;
    }

    return (
        <p className="flex items-center gap-2 text-sm text-muted-foreground" data-test="alerts-owner-only">
            <Lock className="size-4 shrink-0" /> Only the owner can close alerts.
        </p>
    );
}

const MARKED = 'bg-amber-500/15 ring-2 ring-amber-500/60 ring-inset';

function Alerts({ alerts }: { alerts: Alert[] }) {
    // the alert whose detail is open (a sheet over the Overview, like a job's)
    const [open, setOpen] = useState<Alert | null>(null);
    // "Show all N": every open alert in a dialog, ten to a page (the nav's Alerts item is the way to the Alerts page)
    const [all, setAll] = useState(false);

    return (
        <section
            aria-label="Open alerts"
            className="flex flex-col gap-2 rounded-xl border bg-card p-4"
            data-test="alerts"
        >
            <h2 className="flex items-center gap-2 text-base font-medium">
                <BellRing className="size-4" /> Open alerts
                <span className="rounded-full bg-muted px-2 py-0.5 text-xs tabular-nums">
                    {alerts.length}
                </span>
                {alerts.length > SHOWN && (
                    <Button
                        size="sm"
                        variant="outline"
                        className="ml-auto"
                        data-test="alerts-all"
                        onClick={() => setAll(true)}
                    >
                        <List className="size-4" /> Show all {alerts.length}
                    </Button>
                )}
            </h2>
            {alerts.length > 0 && <OwnerNote />}
            {alerts.length === 0 ? (
                <p className="flex items-center gap-2 text-sm text-muted-foreground">
                    <CheckCircle2 className="size-4 text-green-600" /> Nothing
                    needs a look. Failed jobs, long waits, offline runners and
                    approvals show here.
                </p>
            ) : (
                <ul className="flex flex-col gap-2">
                    {alerts.slice(0, SHOWN).map((a) => (
                        <li
                            key={a.id}
                            className="flex flex-wrap items-start gap-x-3 gap-y-2 rounded-lg border bg-muted/40 p-3 text-sm sm:flex-nowrap"
                            data-test="alert-row"
                        >
                            <button
                                type="button"
                                onClick={() => setOpen(a)}
                                aria-label={`Open alert: ${kindOf(a.kind).label}, ${a.subject ?? ''}`}
                                className="-m-1 flex min-w-0 flex-1 basis-[calc(100%-2rem)] items-start gap-3 rounded-lg p-1 text-left hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none sm:basis-auto"
                            >
                                <TriangleAlert className="mt-0.5 size-4 shrink-0 text-amber-600" />
                                <span className="min-w-0 flex-1">
                                    <span className="block font-medium">
                                        {kindOf(a.kind).label}{' '}
                                        <span className="font-normal text-muted-foreground">
                                            · {a.subject}
                                        </span>
                                    </span>
                                    <span className="line-clamp-2 block text-muted-foreground [overflow-wrap:anywhere]">
                                        {plainMessage(a.message)}
                                    </span>
                                    <span className="block text-xs text-muted-foreground">
                                        {fAgo(a.at)}
                                    </span>
                                </span>
                            </button>
                            <AlertActions alert={a} />
                        </li>
                    ))}
                </ul>
            )}
            <Dialog open={all} onOpenChange={setAll}>
                <DialogContent className="scroll-thin max-h-[90vh] overflow-y-auto sm:max-w-[min(64rem,calc(100vw-2rem))]">
                    <DialogHeader>
                        <DialogTitle>All open alerts</DialogTitle>
                        <DialogDescription>
                            {alerts.length} open. Closing one removes it from this list. Pick one to see it in full.
                        </DialogDescription>
                    </DialogHeader>
                    <OwnerNote />
                    <DataTable
                        rows={alerts}
                        columns={ALERT_COLUMNS}
                        getRowId={(a) => a.id}
                        prefix="alerts_"
                        perPage={10}
                        search={false}
                        noun={['alert', 'alerts']}
                        onRowClick={(a) => {
                            setAll(false);
                            setOpen(a);
                        }}
                        empty={<p className="px-4 py-10 text-center text-sm text-muted-foreground">No open alerts.</p>}
                        renderCard={(a) => (
                            <div className="flex flex-col gap-1.5 rounded-xl border bg-card p-3 text-sm">
                                <span className="font-medium">
                                    {kindOf(a.kind).label}{' '}
                                    <span className="font-normal text-muted-foreground">· {a.subject}</span>
                                </span>
                                <span className="text-muted-foreground [overflow-wrap:anywhere]">{plainMessage(a.message)}</span>
                                <span className="text-xs text-muted-foreground">{fAgo(a.at)}</span>
                                <AlertActions alert={a} />
                            </div>
                        )}
                    />
                </DialogContent>
            </Dialog>
            <AlertSheet
                id={open?.id ?? null}
                known={open}
                onClose={() => setOpen(null)}
            />
        </section>
    );
}

export default function FlowOverview({ data }: { data?: Answer<Data> }) {
    // an alert's "Open queue" link marks that queue's row (`/?queue=<name>#queues`); it does not filter the table
    const marked = new URLSearchParams(useLocation().search).get(QUEUE_PARAM);
    const ready = data !== undefined;

    useEffect(() => {
        if (marked !== null && ready) {
            document.getElementById('queues')?.scrollIntoView?.({ block: 'start' });
        }
    }, [marked, ready]);

    // every 5 s; a WebSocket source can take over behind useFlowLive
    useFlowLive(['flow.jobs', 'flow.runners', 'flow.alerts'], {
        only: ['data'],
    });

    return (
        <FlowShell
            title="Flow"
            description="Jobs, pipelines, schedules, webhooks, events and live lines on store-vps. This page refreshes every 5 seconds."
        >
            <Boundary data={data} skeleton={<TilesSkeleton tiles={9} />}>
                {({ overview: o, metrics, alerts }) => (
                    <>
                        <div className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-5">
                            <Tile
                                icon={Radio}
                                label="Status"
                                value={
                                    o.status === 'paused' ? 'Paused' : 'Running'
                                }
                                hint={`v${o.version ?? '?'} · up ${uptime(num(o.upS))}`}
                                tone={
                                    o.status === 'paused' ? 'warn' : undefined
                                }
                            />
                            <Tile
                                icon={Gauge}
                                label="Jobs per minute"
                                value={(o.jobsPerMinute ?? 0).toFixed(1)}
                            />
                            <Tile
                                icon={Hourglass}
                                label="Pending"
                                value={fCount(num(o.pending))}
                            />
                            <Tile
                                icon={PlayCircle}
                                label="Running"
                                value={fCount(num(o.running))}
                            />
                            <Tile
                                icon={XCircle}
                                label="Failed in 7 days"
                                value={fCount(num(o.failed7d))}
                                tone={num(o.failed7d) > 0 ? 'bad' : undefined}
                            />
                            <Tile
                                icon={CheckCircle2}
                                label="Completed in 1 h"
                                value={fCount(num(o.completed1h))}
                            />
                            <Tile
                                icon={Cpu}
                                label="Runners online"
                                value={`${o.runnersOnline ?? 0} / ${o.runnersTotal ?? 0}`}
                                tone={
                                    (o.runnersOnline ?? 0) <
                                    (o.runnersTotal ?? 0)
                                        ? 'warn'
                                        : undefined
                                }
                            />
                            <Tile
                                icon={Layers}
                                label="Live lines"
                                value={fCount(o.liveLines ?? 0)}
                            />
                            <Tile
                                icon={BellRing}
                                label="Open alerts"
                                value={fCount(o.alertsOpen ?? alerts.length)}
                                tone={
                                    (o.alertsOpen ?? 0) > 0 ? 'warn' : undefined
                                }
                            />
                            <Tile
                                icon={TimerReset}
                                label="Flow CPU"
                                value={`${(o.cpuPct ?? 0).toFixed(1)}%`}
                                hint={`${(num(o.rss) / 1048576).toFixed(0)} MB`}
                            />
                        </div>
                        <Alerts alerts={alerts} />
                        <Throughput points={metrics} />
                        <div id="queues" className="scroll-mt-4">
                        <DataTable
                            rows={o.queues ?? []}
                            columns={QUEUE_COLUMNS}
                            getRowId={(q) => q.name}
                            prefix="queues_"
                            search={false}
                            rowClassName={(q) =>
                                marked !== null && q.name === marked
                                    ? MARKED
                                    : undefined
                            }
                            noun={['queue', 'queues']}
                            empty={
                                <div className="flex flex-col items-center gap-2 px-4 py-10 text-center text-sm text-muted-foreground">
                                    <CircleSlash className="size-7" />
                                    No queues yet. A queue appears when the
                                    first job is sent to it.
                                </div>
                            }
                            renderCard={(q) => (
                                <div
                                    className={cn(
                                        'flex flex-col gap-1 rounded-xl border bg-card p-3 text-sm',
                                        marked === q.name && MARKED,
                                    )}
                                    data-marked={marked === q.name ? 'true' : undefined}
                                >
                                    <span className="font-medium">
                                        {q.name}
                                    </span>
                                    <span className="text-muted-foreground">
                                        {num(q.pending)} pending ·{' '}
                                        {num(q.running)} running · longest wait{' '}
                                        {num(q.longestWaitMs) > 0
                                            ? fDuration(num(q.longestWaitMs))
                                            : '—'}
                                    </span>
                                </div>
                            )}
                        />
                        </div>
                    </>
                )}
            </Boundary>
        </FlowShell>
    );
}
